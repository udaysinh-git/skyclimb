//! UI Automation client: lives on one dedicated MTA thread (`Worker`).
//! COM objects never leave that thread; callers get plain `Node` data back.

use std::cell::RefCell;
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_ACCESSDENIED, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, SAFEARRAY,
};
use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayGetDim, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData};
use windows::Win32::System::Variant::{VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I4, VariantClear};
use windows::Win32::UI::Accessibility::*;
use windows::core::{BSTR, Interface, PCWSTR};

use super::win32::{self, Hwnd};

// ---------------------------------------------------------------------------
// Plain data handed to the safe side
// ---------------------------------------------------------------------------

/// `automation_id`, `rect` and `has_text` are part of the M0 cache request and kept for
/// later milestones; the outline does not print them.
#[allow(dead_code)]
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Node {
    pub depth: u16,
    pub runtime_id: Vec<i32>,
    pub control_type: i32,
    pub name: String,
    pub automation_id: String,
    pub enabled: bool,
    pub offscreen: bool,
    /// True when IsPassword is true or could not be read (fail closed).
    pub password: bool,
    pub focused: bool,
    /// left, top, right, bottom. Collected (it is in the cache request) but never printed.
    pub rect: [i32; 4],
    /// Value.Value, fetched in a second pass only for elements whose IsPassword read succeeded and is false.
    pub value: Option<String>,
    /// ToggleState: 0 off, 1 on, 2 indeterminate.
    pub toggle: Option<i32>,
    /// ExpandCollapseState: 0 collapsed, 1 expanded, 2 partially expanded, 3 leaf.
    pub expand: Option<i32>,
    pub selected: bool,
    pub has_invoke: bool,
    pub has_value: bool,
    pub has_toggle: bool,
    pub has_expand: bool,
    pub has_selection_item: bool,
    pub has_text: bool,
    pub has_scroll_item: bool,
    pub has_scroll: bool,
    /// IsKeyboardFocusable: the element takes focus as a control of its own.
    pub focusable: bool,
    /// Value.IsReadOnly, when the element has a Value pattern and the read succeeded.
    pub read_only: Option<bool>,
    /// Every pattern-availability read and the RuntimeId read succeeded: a missing pattern is known
    /// to be missing, not unknown (R3-4).
    pub caps_ok: bool,
    /// The Name, ControlType or IsPassword read failed (R4-6, R5-2): `name` and `control_type` are then defaults,
    /// not what the element is. Kept apart from the values so an empty name read correctly is
    /// not mistaken for one that could not be read.
    pub props_failed: bool,
}

/// R5-2: an IsPassword read as (password, failed). A failed read counts as a password field, so
/// the name stays hidden and nothing is typed, and as a failed property read, so the hidden name
/// is never evidence that the element has no consequential name.
pub fn password_read(read: Option<bool>) -> (bool, bool) {
    match read {
        Some(p) => (p, false),
        None => (true, true),
    }
}

/// How many ancestors of the element under a point are read to find what a click there operates.
pub const OWNER_HOPS: usize = 8;

/// Element identity: (RuntimeId, ControlType).
pub type ElKey = (Vec<i32>, i32);

/// Why an element is no longer the one a step was decided on, if it is not.
pub fn changed(before: &Node, now: &Node) -> Option<String> {
    if before.name != now.name || before.control_type != now.control_type {
        return Some("the element changed before the action (name or role); nothing was sent".into());
    }
    if before.enabled && !now.enabled {
        return Some("the element became disabled before the action; nothing was sent".into());
    }
    if !before.password && now.password {
        return Some("the element is now a password field; nothing was sent".into());
    }
    None
}

/// Direction for the Scroll pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDir {
    Up,
    Down,
    Left,
    Right,
    Top,
    Bottom,
}

/// Result of re-reading one element that an earlier read remembered.
#[derive(Debug, Clone, PartialEq)]
pub enum Fresh {
    Node(Node),
    /// The provider says the element is no longer available, or its identity changed.
    Gone,
    /// No live element remembered for this key (never read, duplicated, or the UIA thread restarted).
    NotCached,
    Error(String),
}

/// Which part of a window to read.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    /// A top-level window (an owned dialog or popup).
    Hwnd(Hwnd),
    /// The subtree under a remembered element.
    Key(ElKey),
    /// The form or dialog a remembered element sits in, read fresh (R3-5): the nearest ancestor
    /// window below the top-level root when there is one (a dialog), else the ancestor two levels up.
    Context(ElKey),
    /// A remembered element and its ancestors, nearest first, up to and including the top-level
    /// root (no subtrees): who owns a part clicked by mouse (R3-4).
    Ancestors(ElKey),
    /// The elements selected now in window `main` (SelectionItem.IsSelected), read live: what an
    /// approval is bound to (R3-6).
    Selected,
}

pub struct LiveAct<H> {
    pub node: Option<Node>,
    pub dispatch: Dispatch,
    pub hook: Option<H>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// One ElementFromHandleBuildCache call with TreeScope_Subtree, control view filter.
    Subtree,
    /// Level by level: one BuildUpdatedCache(TreeScope_Children) per node, budget and deadline checked between nodes.
    Children,
    /// Cached TreeWalker (control view): GetFirstChild/NextSiblingElementBuildCache per node, budget and deadline checked between nodes.
    Walker,
}

impl Strategy {
    pub fn name(self) -> &'static str {
        match self {
            Strategy::Subtree => "subtree",
            Strategy::Children => "children",
            Strategy::Walker => "walker",
        }
    }
    pub fn parse(s: &str) -> Option<Strategy> {
        match s {
            "subtree" => Some(Strategy::Subtree),
            "children" => Some(Strategy::Children),
            "walker" => Some(Strategy::Walker),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub node_budget: usize,
    pub deadline: Duration,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Acquired {
    pub nodes: Vec<Node>,
    /// "budget" or "deadline" if the walk stopped early.
    pub truncated: Option<&'static str>,
    /// True when any part of the read failed or stopped early (child enumeration error,
    /// value pass error, budget, deadline). A partial read must not be used to retire refs.
    pub partial: bool,
    /// Number of cross-process UIA calls issued.
    pub uia_calls: u32,
    /// Per-node errors during the walk (element vanished etc.). Any error sets `partial`.
    pub node_errors: u32,
    /// Time spent inside cross-process UIA calls.
    pub call_us: u64,
    /// Total acquire time (calls + local extraction from the cache).
    pub total_us: u64,
    /// For `Part::Context`: the subtree read is a dialog (a window below the top-level root).
    pub dialog: bool,
}

/// A UIA pattern call. Chosen by the caller from the element's pre-action state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pattern {
    Invoke,
    Toggle,
    Select,
    Expand,
    Collapse,
    SetValue(String),
    Focus,
    ScrollIntoView,
    Scroll(ScrollDir),
}

impl Pattern {
    pub fn route(&self) -> &'static str {
        match self {
            Pattern::Invoke => "Invoke",
            Pattern::Toggle => "Toggle",
            Pattern::Select => "SelectionItem.Select",
            Pattern::Expand => "ExpandCollapse.Expand",
            Pattern::Collapse => "ExpandCollapse.Collapse",
            Pattern::SetValue(_) => "Value.SetValue",
            Pattern::Focus => "SetFocus",
            Pattern::ScrollIntoView => "ScrollItem.ScrollIntoView",
            Pattern::Scroll(_) => "Scroll",
        }
    }
}

thread_local! {
    /// The stop word the running UIA job's operation started at (see `bind_stop`).
    static STOP_BOUND: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Binds the mutating calls of the job running on this thread to the stop word `expect`
/// (`running_word(generation)`); None unbinds, and an unbound call sends nothing.
pub fn bind_stop(expect: Option<u64>) {
    STOP_BOUND.with(|b| b.set(expect));
}

#[derive(Debug, Clone, PartialEq)]
pub enum Dispatch {
    /// No element with that identity in a complete fresh read.
    Stale,
    /// More than one element matches the identity.
    Ambiguous(usize),
    /// Nothing was sent to the app (lookup failed, pattern missing, read-only, decision refused).
    NotSent(String),
    /// The pattern call was made. `Err((message, proves_nothing))`: `proves_nothing` is true only
    /// for errors that mean the provider rejected the call (not enabled, not supported, bad argument).
    Sent {
        pattern: Pattern,
        result: Result<(), (String, bool)>,
        dispatch_us: u64,
    },
}

pub struct ActRead<H> {
    /// The fresh read the ref was resolved against.
    pub pre: Acquired,
    /// The matched element's state before dispatch.
    pub node: Option<Node>,
    pub dispatch: Dispatch,
    /// What the `before` hook returned; it runs only when a pattern was chosen, just before the call.
    pub hook: Option<H>,
}

// ---------------------------------------------------------------------------
// VARIANT / SAFEARRAY helpers
// ---------------------------------------------------------------------------

struct Var(VARIANT);

impl Drop for Var {
    fn drop(&mut self) {
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

/// RuntimeIds are short (a handful of ints); anything longer is treated as malformed.
const MAX_RUNTIME_ID_LEN: usize = 64;

/// Releases a SafeArrayAccessData lock on every path out of `as_i32_array`.
struct ArrayLock(*mut SAFEARRAY);

impl Drop for ArrayLock {
    fn drop(&mut self) {
        unsafe {
            let _ = SafeArrayUnaccessData(self.0);
        }
    }
}

impl Var {
    fn vt(&self) -> u16 {
        unsafe { self.0.Anonymous.Anonymous.vt.0 }
    }
    fn as_bool(&self) -> Option<bool> {
        (self.vt() == VT_BOOL.0).then(|| unsafe { self.0.Anonymous.Anonymous.Anonymous.boolVal.0 != 0 })
    }
    fn as_i32(&self) -> Option<i32> {
        (self.vt() == VT_I4.0).then(|| unsafe { self.0.Anonymous.Anonymous.Anonymous.lVal })
    }
    fn as_string(&self) -> Option<String> {
        (self.vt() == VT_BSTR.0).then(|| unsafe { bstr_string(&self.0.Anonymous.Anonymous.Anonymous.bstrVal) })
    }
    fn as_i32_array(&self) -> Option<Vec<i32>> {
        if self.vt() != (VT_ARRAY.0 | VT_I4.0) {
            return None;
        }
        unsafe {
            let psa = self.0.Anonymous.Anonymous.Anonymous.parray;
            if psa.is_null() || SafeArrayGetDim(psa) != 1 {
                return None;
            }
            let lo = SafeArrayGetLBound(psa, 1).ok()?;
            let hi = SafeArrayGetUBound(psa, 1).ok()?;
            if hi < lo {
                return Some(Vec::new());
            }
            let n = (hi as i64 - lo as i64 + 1) as usize;
            if n > MAX_RUNTIME_ID_LEN {
                return None;
            }
            let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
            SafeArrayAccessData(psa, &mut data).ok()?;
            let _lock = ArrayLock(psa);
            if data.is_null() {
                return None;
            }
            // SAFETY: one-dimensional VT_I4 array, n elements checked against the bounds above,
            // data pointer non-null and locked until `_lock` drops after the copy.
            Some(std::slice::from_raw_parts(data as *const i32, n).to_vec())
        }
    }
    fn bstr(s: &str) -> Var {
        let mut v = VARIANT::default();
        unsafe {
            (*v.Anonymous.Anonymous).vt = VT_BSTR;
            (*v.Anonymous.Anonymous).Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(s));
        }
        Var(v)
    }
    fn i4(x: i32) -> Var {
        let mut v = VARIANT::default();
        unsafe {
            (*v.Anonymous.Anonymous).vt = VT_I4;
            (*v.Anonymous.Anonymous).Anonymous.lVal = x;
        }
        Var(v)
    }
    fn boolean(b: bool) -> Var {
        let mut v = VARIANT::default();
        unsafe {
            (*v.Anonymous.Anonymous).vt = VT_BOOL;
            (*v.Anonymous.Anonymous).Anonymous.boolVal = windows::Win32::Foundation::VARIANT_BOOL(if b { -1 } else { 0 });
        }
        Var(v)
    }
}

/// Most characters walked one by one inside mixed format runs, and most runs, per read.
const RICH_MAX_CHARS: usize = 4000;
const RICH_MAX_RUNS: usize = 2000;

/// The four attributes of a text range; None for each that is mixed (or not given) over it.
unsafe fn rich_attrs(r: &IUIAutomationTextRange) -> (Option<i32>, Option<bool>, Option<String>, Option<f64>, bool) {
    let get = |id: UIA_TEXTATTRIBUTE_ID| unsafe { r.GetAttributeValue(id).ok().map(Var) };
    let w = get(UIA_FontWeightAttributeId);
    let i = get(UIA_IsItalicAttributeId);
    let f = get(UIA_FontNameAttributeId);
    let s = get(UIA_FontSizeAttributeId);
    // A mixed (or unsupported) value comes back as an object rather than a plain value.
    let unknown = |v: &Option<Var>| v.as_ref().is_some_and(|v| v.vt() == windows::Win32::System::Variant::VT_UNKNOWN.0);
    let mixed = unknown(&w) || unknown(&i) || unknown(&f) || unknown(&s);
    let size = s
        .as_ref()
        .and_then(|v| (v.vt() == windows::Win32::System::Variant::VT_R8.0).then(|| unsafe { v.0.Anonymous.Anonymous.Anonymous.dblVal }));
    (
        w.as_ref().and_then(Var::as_i32),
        i.as_ref().and_then(Var::as_bool),
        f.as_ref().and_then(Var::as_string),
        size,
        mixed,
    )
}

/// The document range as runs of equal formatting.
unsafe fn rich_runs(doc: &IUIAutomationTextRange) -> windows::core::Result<Vec<crate::richtext::Run>> {
    use crate::richtext::Run;
    unsafe {
        let (w, i, f, s, mixed) = rich_attrs(doc);
        if !mixed {
            let text = bstr_string(&doc.GetText(RICH_MAX_CHARS as i32 * 2)?);
            return Ok(vec![Run {
                text,
                weight: w,
                italic: i,
                font: f,
                size: s,
            }]);
        }
        let mut runs: Vec<Run> = Vec::new();
        let mut walked = 0usize;
        let push = |runs: &mut Vec<Run>, r: Run| match runs.last_mut() {
            Some(l) if l.weight == r.weight && l.italic == r.italic && l.font == r.font && l.size == r.size => l.text.push_str(&r.text),
            _ => runs.push(r),
        };
        let unit = doc.Clone()?;
        unit.MoveEndpointByRange(TextPatternRangeEndpoint_End, &unit, TextPatternRangeEndpoint_Start)?;
        let mut steps = 0usize;
        loop {
            steps += 1;
            if steps > RICH_MAX_RUNS || walked > RICH_MAX_CHARS {
                break;
            }
            unit.ExpandToEnclosingUnit(TextUnit_Format)?;
            // Clipped to the document's end.
            if unit.CompareEndpoints(TextPatternRangeEndpoint_End, doc, TextPatternRangeEndpoint_End)? > 0 {
                unit.MoveEndpointByRange(TextPatternRangeEndpoint_End, doc, TextPatternRangeEndpoint_End)?;
            }
            let text = bstr_string(&unit.GetText(-1)?);
            if text.is_empty() {
                break;
            }
            let (w, i, f, s, mixed) = rich_attrs(&unit);
            if !mixed || text.chars().count() <= 1 {
                walked += text.chars().count();
                push(
                    &mut runs,
                    Run {
                        text,
                        weight: w,
                        italic: i,
                        font: f,
                        size: s,
                    },
                );
            } else {
                // Format units the app does not split: one character at a time.
                let ch = unit.Clone()?;
                ch.MoveEndpointByRange(TextPatternRangeEndpoint_End, &ch, TextPatternRangeEndpoint_Start)?;
                loop {
                    ch.ExpandToEnclosingUnit(TextUnit_Character)?;
                    if ch.CompareEndpoints(TextPatternRangeEndpoint_Start, &unit, TextPatternRangeEndpoint_End)? >= 0 {
                        break;
                    }
                    let t = bstr_string(&ch.GetText(-1)?);
                    if t.is_empty() || walked > RICH_MAX_CHARS {
                        break;
                    }
                    walked += t.chars().count();
                    let (w, i, f, s, _) = rich_attrs(&ch);
                    push(
                        &mut runs,
                        Run {
                            text: t,
                            weight: w,
                            italic: i,
                            font: f,
                            size: s,
                        },
                    );
                    if ch.Move(TextUnit_Character, 1)? == 0 {
                        break;
                    }
                }
            }
            if unit.Move(TextUnit_Format, 1)? == 0 {
                break;
            }
            if unit.CompareEndpoints(TextPatternRangeEndpoint_Start, doc, TextPatternRangeEndpoint_End)? >= 0 {
                break;
            }
        }
        Ok(runs)
    }
}

fn bstr_string(b: &BSTR) -> String {
    String::from_utf16_lossy(b)
}

fn cached(el: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<Var> {
    unsafe { el.GetCachedPropertyValue(id).ok().map(Var) }
}

/// UIA returns S_OK with a null out pointer for "no such element" (no child, no sibling, no match).
/// windows-rs surfaces that as an `Err` whose HRESULT is S_OK; map it to `Ok(None)`.
fn opt<T>(r: windows::core::Result<T>) -> windows::core::Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.code().is_ok() => Ok(None),
        Err(e) => Err(e),
    }
}

/// Errors that mean the provider refused the call, so nothing happened in the app.
fn proves_nothing(e: &windows::core::Error) -> bool {
    let c = e.code().0 as u32;
    c == UIA_E_ELEMENTNOTENABLED
        || c == UIA_E_NOTSUPPORTED
        || c == UIA_E_INVALIDOPERATION
        || e.code() == E_INVALIDARG
        || e.code() == E_NOTIMPL
        || e.code() == E_NOINTERFACE
        || e.code() == E_ACCESSDENIED
}

/// A pattern call's error as the reply says it: access denied from an app that runs as
/// administrator gets the plain reason and what lifts it.
fn call_error(e: &windows::core::Error) -> String {
    pattern_error_text(e.code() == E_ACCESSDENIED, &e.to_string())
}

fn pattern_error_text(access_denied: bool, raw: &str) -> String {
    if access_denied {
        format!("{} ({raw})", crate::keys::ELEVATED)
    } else {
        raw.to_string()
    }
}

// ---------------------------------------------------------------------------
// The client
// ---------------------------------------------------------------------------

/// Value.Value is deliberately absent: values are fetched in `fill_values`, after IsPassword is known.
const CACHED_PROPS: &[UIA_PROPERTY_ID] = &[
    UIA_ControlTypePropertyId,
    UIA_NamePropertyId,
    UIA_AutomationIdPropertyId,
    UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_RuntimeIdPropertyId,
    UIA_HasKeyboardFocusPropertyId,
    UIA_ToggleToggleStatePropertyId,
    UIA_ExpandCollapseExpandCollapseStatePropertyId,
    UIA_SelectionItemIsSelectedPropertyId,
    UIA_IsInvokePatternAvailablePropertyId,
    UIA_IsValuePatternAvailablePropertyId,
    UIA_IsTogglePatternAvailablePropertyId,
    UIA_IsExpandCollapsePatternAvailablePropertyId,
    UIA_IsSelectionItemPatternAvailablePropertyId,
    UIA_IsTextPatternAvailablePropertyId,
    UIA_IsScrollItemPatternAvailablePropertyId,
    UIA_IsScrollPatternAvailablePropertyId,
    UIA_IsKeyboardFocusablePropertyId,
    UIA_ValueIsReadOnlyPropertyId,
];

/// Live elements remembered per window, so a later step can re-read or act on one element without a
/// full read. `None` marks a key seen more than once (never act on a guess).
type LiveMap = HashMap<Hwnd, HashMap<ElKey, Option<IUIAutomationElement>>>;

pub struct Uia {
    auto: IUIAutomation,
    req_subtree: IUIAutomationCacheRequest,
    req_element: IUIAutomationCacheRequest,
    req_children: IUIAutomationCacheRequest,
    /// RuntimeId, IsPassword, Value.Value; element scope.
    req_value: IUIAutomationCacheRequest,
    /// Same properties, subtree scope, filtered to control view AND IsValuePatternAvailable AND NOT IsPassword.
    req_value_tree: IUIAutomationCacheRequest,
    walker: IUIAutomationTreeWalker,
    live: RefCell<LiveMap>,
}

impl Uia {
    /// Must run on the thread that will own the client, after COM is initialised as MTA.
    fn new(connection_ms: u32, transaction_ms: u32) -> Result<Uia, String> {
        unsafe {
            let auto: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("CoCreateInstance(CUIAutomation8): {e}"))?;
            let a2: IUIAutomation2 = auto.cast().map_err(|e| format!("IUIAutomation2: {e}"))?;
            a2.SetAutoSetFocus(false).map_err(|e| format!("SetAutoSetFocus: {e}"))?;
            a2.SetConnectionTimeout(connection_ms)
                .map_err(|e| format!("SetConnectionTimeout: {e}"))?;
            a2.SetTransactionTimeout(transaction_ms)
                .map_err(|e| format!("SetTransactionTimeout: {e}"))?;
            let control_view = auto.ControlViewCondition().map_err(|e| e.to_string())?;
            let make = |scope: TreeScope| -> windows::core::Result<IUIAutomationCacheRequest> {
                let r = auto.CreateCacheRequest()?;
                for p in CACHED_PROPS {
                    r.AddProperty(*p)?;
                }
                r.SetTreeScope(scope)?;
                r.SetTreeFilter(&control_view)?;
                r.SetAutomationElementMode(AutomationElementMode_Full)?;
                Ok(r)
            };
            let req_subtree = make(TreeScope_Subtree).map_err(|e| e.to_string())?;
            let req_element = make(TreeScope_Element).map_err(|e| e.to_string())?;
            let req_children = make(TreeScope_Children).map_err(|e| e.to_string())?;
            let value_req = |scope: TreeScope| -> windows::core::Result<IUIAutomationCacheRequest> {
                let r = auto.CreateCacheRequest()?;
                r.AddProperty(UIA_RuntimeIdPropertyId)?;
                r.AddProperty(UIA_IsPasswordPropertyId)?;
                r.AddProperty(UIA_ValueValuePropertyId)?;
                r.SetTreeScope(scope)?;
                r.SetAutomationElementMode(AutomationElementMode_None)?;
                if scope == TreeScope_Subtree {
                    let has_value = auto.CreatePropertyCondition(UIA_IsValuePatternAvailablePropertyId, &Var::boolean(true).0)?;
                    let not_password = auto.CreatePropertyCondition(UIA_IsPasswordPropertyId, &Var::boolean(false).0)?;
                    let cond = auto.CreateAndCondition(&has_value, &not_password)?;
                    r.SetTreeFilter(&auto.CreateAndCondition(&control_view, &cond)?)?;
                }
                Ok(r)
            };
            let req_value = value_req(TreeScope_Element).map_err(|e| format!("value request: {e}"))?;
            let req_value_tree = value_req(TreeScope_Subtree).map_err(|e| format!("value request: {e}"))?;
            let walker = auto.CreateTreeWalker(&control_view).map_err(|e| e.to_string())?;
            Ok(Uia {
                auto,
                req_subtree,
                req_element,
                req_children,
                req_value,
                req_value_tree,
                walker,
                live: RefCell::new(HashMap::new()),
            })
        }
    }

    fn extract(&self, el: &IUIAutomationElement, depth: u16) -> Node {
        unsafe {
            let b = |id| cached(el, id).and_then(|v| v.as_bool()).unwrap_or(false);
            let caps = [
                UIA_IsInvokePatternAvailablePropertyId,
                UIA_IsValuePatternAvailablePropertyId,
                UIA_IsTogglePatternAvailablePropertyId,
                UIA_IsExpandCollapsePatternAvailablePropertyId,
                UIA_IsSelectionItemPatternAvailablePropertyId,
                UIA_IsTextPatternAvailablePropertyId,
                UIA_IsKeyboardFocusablePropertyId,
            ];
            let caps_ok = caps.iter().all(|&id| cached(el, id).and_then(|v| v.as_bool()).is_some());
            let ct = el.CachedControlType();
            let name = el.CachedName();
            // R5-2: a failed IsPassword read still counts as a password field (the name is hidden),
            // and it also marks the node unread, so its hidden name is never taken as "no name".
            let (password, password_failed) = password_read(el.CachedIsPassword().map(|x| x.as_bool()).ok());
            let props_failed = ct.is_err() || name.is_err() || password_failed;
            let mut n = Node {
                depth,
                control_type: ct.map(|c| c.0).unwrap_or(0),
                name: name.map(|s| bstr_string(&s)).unwrap_or_default(),
                props_failed,
                automation_id: el.CachedAutomationId().map(|s| bstr_string(&s)).unwrap_or_default(),
                enabled: el.CachedIsEnabled().map(|x| x.as_bool()).unwrap_or(true),
                offscreen: el.CachedIsOffscreen().map(|x| x.as_bool()).unwrap_or(false),
                password,
                focused: el.CachedHasKeyboardFocus().map(|x| x.as_bool()).unwrap_or(false),
                rect: el
                    .CachedBoundingRectangle()
                    .map(|r| [r.left, r.top, r.right, r.bottom])
                    .unwrap_or_default(),
                runtime_id: cached(el, UIA_RuntimeIdPropertyId)
                    .and_then(|v| v.as_i32_array())
                    .unwrap_or_default(),
                has_invoke: b(UIA_IsInvokePatternAvailablePropertyId),
                has_value: b(UIA_IsValuePatternAvailablePropertyId),
                has_toggle: b(UIA_IsTogglePatternAvailablePropertyId),
                has_expand: b(UIA_IsExpandCollapsePatternAvailablePropertyId),
                has_selection_item: b(UIA_IsSelectionItemPatternAvailablePropertyId),
                has_text: b(UIA_IsTextPatternAvailablePropertyId),
                has_scroll_item: b(UIA_IsScrollItemPatternAvailablePropertyId),
                has_scroll: b(UIA_IsScrollPatternAvailablePropertyId),
                focusable: b(UIA_IsKeyboardFocusablePropertyId),
                caps_ok,
                ..Default::default()
            };
            if n.runtime_id.is_empty() {
                n.caps_ok = false;
            }
            if n.has_value {
                n.read_only = cached(el, UIA_ValueIsReadOnlyPropertyId).and_then(|v| v.as_bool());
            }
            // A field that says it is a password field never shows its name: some apps put the secret,
            // or a hint about it, there.
            // An IsPassword that cannot be read counts as a password field here too.
            if n.password {
                n.name.clear();
            }
            if n.has_toggle {
                n.toggle = cached(el, UIA_ToggleToggleStatePropertyId).and_then(|v| v.as_i32());
            }
            if n.has_expand {
                n.expand = cached(el, UIA_ExpandCollapseExpandCollapseStatePropertyId).and_then(|v| v.as_i32());
            }
            if n.has_selection_item {
                n.selected = b(UIA_SelectionItemIsSelectedPropertyId);
            }
            n
        }
    }

    /// Walks the cached tree. `els` receives the element for each node when `keep` is set.
    fn walk_cached(&self, el: &IUIAutomationElement, depth: u16, acq: &mut Acquired, els: &mut Vec<IUIAutomationElement>, keep: bool) {
        acq.nodes.push(self.extract(el, depth));
        if keep {
            els.push(el.clone());
        }
        unsafe {
            match opt(el.GetCachedChildren()) {
                Ok(Some(kids)) => {
                    let len = match kids.Length() {
                        Ok(l) => l,
                        Err(_) => {
                            acq.node_errors += 1;
                            return;
                        }
                    };
                    for i in 0..len {
                        match kids.GetElement(i) {
                            Ok(k) => self.walk_cached(&k, depth + 1, acq, els, keep),
                            Err(_) => acq.node_errors += 1,
                        }
                    }
                }
                Ok(None) => {}
                Err(_) => acq.node_errors += 1,
            }
        }
    }

    /// Second pass: Value.Value only for elements whose first-pass IsPassword read succeeded and
    /// was false. Each response carries IsPassword again; a value is dropped unless that also reads false.
    ///
    /// Up to `PER_ELEMENT_VALUES` elements: one BuildUpdatedCache per element (cheap for typical
    /// windows). Above that, one cached subtree read filtered to value-capable, non-password elements.
    fn fill_values(&self, root: &IUIAutomationElement, acq: &mut Acquired, els: &[IUIAutomationElement]) {
        let want: Vec<usize> = (0..acq.nodes.len())
            .filter(|&i| acq.nodes[i].has_value && !acq.nodes[i].password)
            .collect();
        if want.is_empty() {
            return;
        }
        let t = Instant::now();
        if els.len() == acq.nodes.len() && want.len() <= PER_ELEMENT_VALUES {
            for i in want {
                acq.uia_calls += 1;
                match unsafe { els[i].BuildUpdatedCache(&self.req_value) } {
                    Ok(el) => {
                        if let Some(v) = value_if_not_password(&el) {
                            acq.nodes[i].value = Some(v);
                        }
                    }
                    Err(_) => acq.node_errors += 1,
                }
            }
            acq.call_us += t.elapsed().as_micros() as u64;
            return;
        }
        let built = unsafe { root.BuildUpdatedCache(&self.req_value_tree) };
        acq.call_us += t.elapsed().as_micros() as u64;
        acq.uia_calls += 1;
        let Ok(tree) = built else {
            acq.node_errors += 1;
            return;
        };
        // RuntimeId -> value; None marks a RuntimeId seen twice (never guess which value is whose).
        let mut values: HashMap<Vec<i32>, Option<String>> = HashMap::new();
        let mut stack = vec![tree];
        while let Some(el) = stack.pop() {
            let rid = cached(&el, UIA_RuntimeIdPropertyId)
                .and_then(|v| v.as_i32_array())
                .unwrap_or_default();
            if !rid.is_empty()
                && let Some(v) = value_if_not_password(&el)
            {
                values.entry(rid).and_modify(|e| *e = None).or_insert(Some(v));
            }
            unsafe {
                match opt(el.GetCachedChildren()) {
                    Ok(Some(kids)) => {
                        for j in 0..kids.Length().unwrap_or(0) {
                            match kids.GetElement(j) {
                                Ok(k) => stack.push(k),
                                Err(_) => acq.node_errors += 1,
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(_) => acq.node_errors += 1,
                }
            }
        }
        for i in want {
            let n = &mut acq.nodes[i];
            if !n.runtime_id.is_empty()
                && let Some(Some(v)) = values.get(&n.runtime_id)
            {
                n.value = Some(v.clone());
            }
        }
    }

    pub fn acquire(&self, h: Hwnd, strategy: Strategy, limits: Limits) -> Result<Acquired, String> {
        self.acquire_inner(h, strategy, limits, false).map(|(a, _)| a)
    }

    /// With `keep`, also returns the live element for each node (Subtree strategy only; empty otherwise).
    fn acquire_inner(
        &self,
        h: Hwnd,
        strategy: Strategy,
        limits: Limits,
        keep: bool,
    ) -> Result<(Acquired, Vec<IUIAutomationElement>), String> {
        let start = Instant::now();
        let mut acq = Acquired::default();
        let mut els = Vec::new();
        let hw = HWND(h as *mut core::ffi::c_void);
        let root = match strategy {
            Strategy::Subtree => unsafe {
                let t = Instant::now();
                let root = self
                    .auto
                    .ElementFromHandleBuildCache(hw, &self.req_subtree)
                    .map_err(|e| format!("subtree: {e}"))?;
                acq.call_us = t.elapsed().as_micros() as u64;
                acq.uia_calls = 1;
                self.walk_cached(&root, 0, &mut acq, &mut els, true);
                root
            },
            Strategy::Children => unsafe {
                let t = Instant::now();
                let root = self
                    .auto
                    .ElementFromHandleBuildCache(hw, &self.req_element)
                    .map_err(|e| format!("root: {e}"))?;
                acq.call_us += t.elapsed().as_micros() as u64;
                acq.uia_calls += 1;
                let mut stack: Vec<(IUIAutomationElement, u16)> = vec![(root.clone(), 0)];
                while let Some((el, d)) = stack.pop() {
                    acq.nodes.push(self.extract(&el, d));
                    if acq.nodes.len() >= limits.node_budget {
                        acq.truncated = Some("budget");
                        break;
                    }
                    if start.elapsed() >= limits.deadline {
                        acq.truncated = Some("deadline");
                        break;
                    }
                    let t = Instant::now();
                    let upd = el.BuildUpdatedCache(&self.req_children);
                    acq.call_us += t.elapsed().as_micros() as u64;
                    acq.uia_calls += 1;
                    let upd = match upd {
                        Ok(u) => u,
                        Err(_) => {
                            acq.node_errors += 1;
                            continue;
                        }
                    };
                    match opt(upd.GetCachedChildren()) {
                        Ok(Some(kids)) => {
                            let len = match kids.Length() {
                                Ok(l) => l,
                                Err(_) => {
                                    acq.node_errors += 1;
                                    continue;
                                }
                            };
                            for i in (0..len).rev() {
                                match kids.GetElement(i) {
                                    Ok(k) => stack.push((k, d + 1)),
                                    Err(_) => acq.node_errors += 1,
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(_) => acq.node_errors += 1,
                    }
                }
                root
            },
            Strategy::Walker => unsafe {
                let t = Instant::now();
                let root = self
                    .auto
                    .ElementFromHandleBuildCache(hw, &self.req_element)
                    .map_err(|e| format!("root: {e}"))?;
                acq.call_us += t.elapsed().as_micros() as u64;
                acq.uia_calls += 1;
                self.walk_walker(root.clone(), 0, start, limits, &mut acq);
                root
            },
        };
        self.fill_values(&root, &mut acq, &els);
        if !keep {
            els.clear();
        }
        acq.partial = acq.node_errors > 0 || acq.truncated.is_some();
        acq.total_us = start.elapsed().as_micros() as u64;
        Ok((acq, els))
    }

    /// Returns false when the walk must stop (budget or deadline).
    fn walk_walker(&self, el: IUIAutomationElement, depth: u16, start: Instant, limits: Limits, acq: &mut Acquired) -> bool {
        acq.nodes.push(self.extract(&el, depth));
        if acq.nodes.len() >= limits.node_budget {
            acq.truncated = Some("budget");
            return false;
        }
        if start.elapsed() >= limits.deadline {
            acq.truncated = Some("deadline");
            return false;
        }
        unsafe {
            let t = Instant::now();
            let first = opt(self.walker.GetFirstChildElementBuildCache(&el, &self.req_element));
            acq.call_us += t.elapsed().as_micros() as u64;
            acq.uia_calls += 1;
            let mut child = match first {
                Ok(c) => c,
                Err(_) => {
                    acq.node_errors += 1;
                    None
                }
            };
            while let Some(c) = child {
                if !self.walk_walker(c.clone(), depth + 1, start, limits, acq) {
                    return false;
                }
                let t = Instant::now();
                let next = opt(self.walker.GetNextSiblingElementBuildCache(&c, &self.req_element));
                acq.call_us += t.elapsed().as_micros() as u64;
                acq.uia_calls += 1;
                child = match next {
                    Ok(n) => n,
                    Err(_) => {
                        acq.node_errors += 1;
                        None
                    }
                };
            }
        }
        true
    }

    // -----------------------------------------------------------------------
    // Act by identity (MCP `act`). UIA patterns only: no SendInput, no mouse.
    // -----------------------------------------------------------------------

    /// Fresh read of the window and its `extra` surfaces, resolve (RuntimeId, ControlType) to exactly
    /// one element, let `decide` pick the pattern from its current state, run `before` (the on-screen
    /// pointer), then make that one pattern call. Never falls back.
    #[allow(clippy::too_many_arguments)]
    pub fn act<H>(
        &self,
        h: Hwnd,
        extra: &[Hwnd],
        runtime_id: &[i32],
        control_type: i32,
        limits: Limits,
        decide: impl Fn(&Node, bool) -> Result<Pattern, String>,
        before: impl FnOnce(&Node) -> H,
        recheck: bool,
    ) -> Result<ActRead<H>, String> {
        let (pre, els) = self.read_window_els(h, extra, limits)?;
        let hits: Vec<usize> = if runtime_id.is_empty() {
            Vec::new()
        } else {
            pre.nodes
                .iter()
                .enumerate()
                .filter(|(_, n)| n.control_type == control_type && n.runtime_id == runtime_id)
                .map(|(i, _)| i)
                .collect()
        };
        let mut hook = None;
        let (node, dispatch) = match hits.as_slice() {
            [] if pre.partial => (None, Dispatch::NotSent("element not found and the read was partial".into())),
            [] => (None, Dispatch::Stale),
            [i] => {
                let node = pre.nodes[*i].clone();
                // The last decision before the dispatch is the final one (an approval is used there).
                let d = match (decide(&node, !recheck), els.get(*i)) {
                    (Err(why), _) => Dispatch::NotSent(why),
                    (Ok(_), None) => Dispatch::NotSent("no live element for the match".into()),
                    (Ok(p), Some(el)) => {
                        hook = Some(before(&node));
                        match if recheck {
                            self.recheck(el, &(runtime_id.to_vec(), control_type), &node, &decide)
                        } else {
                            Ok(p)
                        } {
                            Ok(p) => self.dispatch(el, p),
                            Err(d) => d,
                        }
                    }
                };
                (Some(node), d)
            }
            many => (None, Dispatch::Ambiguous(many.len())),
        };
        Ok(ActRead { pre, node, dispatch, hook })
    }

    /// Re-reads the remembered element, then decides and dispatches exactly like `act`, without a
    /// full read. None when there is no remembered element or it could not be re-read: the caller
    /// then uses `act`, which decides from a full read.
    pub fn act_live<H>(
        &self,
        main: Hwnd,
        key: &ElKey,
        decide: impl Fn(&Node, bool) -> Result<Pattern, String>,
        before: impl FnOnce(&Node) -> H,
        recheck: bool,
    ) -> Option<LiveAct<H>> {
        let el = self.live_el(main, key)?;
        let Fresh::Node(n) = self.refresh_el(&el, key) else {
            return None;
        };
        let mut hook = None;
        let dispatch = match decide(&n, !recheck) {
            Err(why) => Dispatch::NotSent(why),
            Ok(p) => {
                hook = Some(before(&n));
                match if recheck { self.recheck(&el, key, &n, &decide) } else { Ok(p) } {
                    Ok(p) => self.dispatch(&el, p),
                    Err(d) => d,
                }
            }
        };
        Some(LiveAct {
            node: Some(n),
            dispatch,
            hook,
        })
    }

    /// After the pointer moved (which can take a while): the element again, which must be the same
    /// one in the same state, decided again (the gate, with the stop flag, runs inside `decide`).
    fn recheck(
        &self,
        el: &IUIAutomationElement,
        key: &ElKey,
        before: &Node,
        decide: &dyn Fn(&Node, bool) -> Result<Pattern, String>,
    ) -> Result<Pattern, Dispatch> {
        match self.refresh_el(el, key) {
            Fresh::Node(n) => {
                if let Some(why) = changed(before, &n) {
                    return Err(Dispatch::NotSent(why));
                }
                decide(&n, true).map_err(Dispatch::NotSent)
            }
            Fresh::Gone => Err(Dispatch::Stale),
            Fresh::NotCached | Fresh::Error(_) => Err(Dispatch::NotSent("the element could not be re-read after the pointer moved".into())),
        }
    }

    /// The first half of `act_live`, for the worker process: the remembered element's fresh state, or
    /// None when it is not remembered or cannot be re-read on its own.
    pub fn resolve_live(&self, main: Hwnd, key: &ElKey) -> Option<Node> {
        let el = self.live_el(main, key)?;
        match self.refresh_el(&el, key) {
            Fresh::Node(n) => Some(n),
            _ => None,
        }
    }

    /// The second half: one pattern call on the remembered element with this key.
    pub fn dispatch_key(&self, main: Hwnd, key: &ElKey, p: Pattern, expect: u64) -> Dispatch {
        bind_stop(Some(expect));
        let d = match self.live_el(main, key) {
            Some(el) => self.dispatch(&el, p),
            None => Dispatch::NotSent("no live element for the match".into()),
        };
        bind_stop(None);
        d
    }

    /// Asks a window for its UIA root and document the way a screen reader would. Chromium turns its
    /// accessibility tree on when a client queries it like this. Returns how many queries answered.
    pub fn poke(&self, h: Hwnd) -> u32 {
        let mut answered = 0;
        let mut hs = vec![h];
        hs.extend(
            win32::child_windows(h)
                .into_iter()
                .filter(|&c| win32::class_name(c) == "Chrome_RenderWidgetHostHWND")
                .take(4),
        );
        unsafe {
            for x in hs {
                let Ok(root) = self.auto.ElementFromHandle(HWND(x as *mut core::ffi::c_void)) else {
                    continue;
                };
                answered += u32::from(root.CurrentName().is_ok());
                let Ok(cond) = self
                    .auto
                    .CreatePropertyCondition(UIA_ControlTypePropertyId, &Var::i4(UIA_DocumentControlTypeId.0).0)
                else {
                    continue;
                };
                if let Ok(Some(doc)) = opt(root.FindFirst(TreeScope_Subtree, &cond)) {
                    answered += 1;
                    let _ = doc.CurrentName();
                    let _ = doc.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId);
                }
            }
        }
        answered
    }

    /// The element under a physical screen point, then up to eight of its ancestors (below the desktop),
    /// and the top-level window that holds it. Elements of `skip_pid` (skyclimb's own overlay) are looked
    /// through. Values are read only for elements whose IsPassword reads false. Every element is
    /// remembered under that window, so a ref to it can be acted on without a full read.
    ///
    /// `only_pid` (test points only, 0 otherwise): resolve within that process's windows even when another
    /// window covers the point (a locked session's lock screen covers everything).
    pub fn element_at(&self, x: i32, y: i32, skip_pid: u32, only_pid: u32) -> Result<Pointed, String> {
        unsafe {
            let mut top = win32::root_window_at_physical(x, y);
            let mut searched = false;
            let el = if only_pid != 0 && win32::window_pid(top) != only_pid {
                searched = true;
                let (t, el) = self.beneath(x, y, &|w| win32::window_pid(w) == only_pid)?;
                top = t;
                el
            } else {
                let pt = windows::Win32::Foundation::POINT { x, y };
                let el = self
                    .auto
                    .ElementFromPointBuildCache(pt, &self.req_element)
                    .map_err(|e| format!("element from point: {e}"))?;
                let pid = el.CurrentProcessId().map(|p| p as u32).unwrap_or(0);
                if pid == skip_pid || (top != 0 && win32::window_pid(top) == skip_pid) {
                    searched = true;
                    let (t, el) = self.beneath(x, y, &|w| win32::window_pid(w) != skip_pid)?;
                    top = t;
                    el
                } else {
                    el
                }
            };
            if top == 0 {
                return Err("no window under the point".into());
            }
            // The fence: skyclimb's pop-up takes clicks, so a point on it is on it; nothing there
            // is read, and a click there would not reach the window behind.
            if win32::is_own_ui_window(top) {
                return Err("the point is on skyclimb's own window; nothing there is read or clicked".into());
            }
            let desktop = self.auto.GetRootElement().map_err(|e| e.to_string())?;
            let mut chain = vec![self.with_value(&el)];
            let mut els = vec![el.clone()];
            let mut cur = el;
            // R4-18 follow-up: eight ancestors, so an actionable owner a few wrappers up is found;
            // a chain that ends without one still fails closed (keys::click_owner).
            for _ in 0..OWNER_HOPS {
                let Ok(Some(p)) = opt(self.walker.GetParentElementBuildCache(&cur, &self.req_element)) else {
                    break;
                };
                if self.auto.CompareElements(&p, &desktop).map(|b| b.as_bool()).unwrap_or(true) {
                    break;
                }
                chain.push(self.extract(&p, 0));
                els.push(p.clone());
                cur = p;
            }
            self.remember(top, &chain, &els, false);
            Ok(Pointed { top, chain, searched })
        }
    }

    /// The element with keyboard focus, when its top-level window is `main` or owned by it (a dialog).
    /// Remembered under `main`, so its key can be compared with a ref's. The value is not read.
    pub fn focused(&self, main: Hwnd) -> Option<Node> {
        unsafe {
            let el = self.auto.GetFocusedElementBuildCache(&self.req_element).ok()?;
            // Keyboard focus is in the foreground window; it counts when that is `main` or its dialog.
            let pid = el.CurrentProcessId().map(|p| p as u32).unwrap_or(0);
            let fg = win32::foreground();
            let mine = (fg == main || win32::owner(fg) == main) && pid != 0 && pid == win32::window_pid(fg);
            if !mine {
                return None;
            }
            let n = self.extract(&el, 0);
            self.remember(main, std::slice::from_ref(&n), std::slice::from_ref(&el), false);
            Some(n)
        }
    }

    /// The topmost window under the point that `keep` accepts, and its smallest element there.
    fn beneath(&self, x: i32, y: i32, keep: &dyn Fn(Hwnd) -> bool) -> Result<(Hwnd, IUIAutomationElement), String> {
        let top = win32::top_level_windows()
            .into_iter()
            .find(|&w| {
                if !keep(w) || win32::is_click_through(w) {
                    return false;
                }
                let i = win32::info(w);
                i.visible && !i.cloaked && win32::window_rect(w).is_some_and(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3])
            })
            .ok_or("no window under the point")?;
        // The fence: the first window that takes clicks there is skyclimb's own, so a click at the
        // point would land on it, never on what is behind it.
        if win32::is_own_ui_window(top) {
            return Err("the point is on skyclimb's own window; nothing there is read or clicked".into());
        }
        unsafe {
            let root = self
                .auto
                .ElementFromHandleBuildCache(HWND(top as *mut core::ffi::c_void), &self.req_element)
                .map_err(|e| format!("root: {e}"))?;
            let cond = self.auto.ControlViewCondition().map_err(|e| e.to_string())?;
            let mut best = (i64::MAX, root.clone());
            if let Ok(Some(all)) = opt(root.FindAllBuildCache(TreeScope_Descendants, &cond, &self.req_element)) {
                for i in 0..all.Length().unwrap_or(0) {
                    let Ok(e) = all.GetElement(i) else { continue };
                    let n = self.extract(&e, 0);
                    let r = n.rect;
                    let area = (r[2] - r[0]) as i64 * (r[3] - r[1]) as i64;
                    if !n.offscreen && x >= r[0] && x < r[2] && y >= r[1] && y < r[3] && area > 0 && area < best.0 {
                        best = (area, e);
                    }
                }
            }
            Ok((top, best.1))
        }
    }

    /// `extract` plus the value, read only when this element says it is not a password field.
    fn with_value(&self, el: &IUIAutomationElement) -> Node {
        let mut n = self.extract(el, 0);
        if n.has_value
            && !n.password
            && let Ok(v) = unsafe { el.BuildUpdatedCache(&self.req_value) }
        {
            n.value = value_if_not_password(&v);
        }
        n
    }

    /// Screen rects of the first match of `phrase` in the remembered element's text (TextPattern
    /// FindText, case sensitive). Ok(None) when the element has no TextPattern; an empty list when the
    /// phrase is not there.
    pub fn text_rects(&self, main: Hwnd, key: &ElKey, phrase: &str) -> Result<Option<Vec<[i32; 4]>>, String> {
        let el = self.live_el(main, key).ok_or("the element is not remembered: snapshot first")?;
        unsafe {
            let Ok(tp) = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) else {
                return Ok(None);
            };
            let doc = tp.DocumentRange().map_err(|e| format!("text range: {e}"))?;
            let Some(found) = opt(doc.FindText(&BSTR::from(phrase), false, false)).map_err(|e| format!("FindText: {e}"))? else {
                return Ok(Some(Vec::new()));
            };
            let sa = found.GetBoundingRectangles().map_err(|e| format!("text rects: {e}"))?;
            Ok(Some(doubles_to_rects(sa)))
        }
    }

    /// V-5: the `n` characters right before the caret in the remembered element, and whether the
    /// selection is a bare caret (one empty range). Ok(None) when the element has no TextPattern.
    pub fn before_caret(&self, main: Hwnd, key: &ElKey, n: u32) -> Result<Option<(String, bool)>, String> {
        let el = self.live_el(main, key).ok_or("the element is not remembered: snapshot first")?;
        unsafe {
            let Ok(tp) = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) else {
                return Ok(None);
            };
            let sel = tp.GetSelection().map_err(|e| format!("selection: {e}"))?;
            if sel.Length().map_err(|e| format!("selection: {e}"))? != 1 {
                return Ok(Some((String::new(), false)));
            }
            let caret = sel.GetElement(0).map_err(|e| format!("selection: {e}"))?;
            let bare = caret
                .CompareEndpoints(TextPatternRangeEndpoint_Start, &caret, TextPatternRangeEndpoint_End)
                .map_err(|e| format!("selection: {e}"))?
                == 0;
            let back = caret.Clone().map_err(|e| format!("text range: {e}"))?;
            back.MoveEndpointByRange(TextPatternRangeEndpoint_End, &caret, TextPatternRangeEndpoint_Start)
                .map_err(|e| format!("text range: {e}"))?;
            back.MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -(n.min(100_000) as i32))
                .map_err(|e| format!("text range: {e}"))?;
            let text = bstr_string(&back.GetText(n.min(100_000) as i32 * 2 + 8).map_err(|e| format!("text: {e}"))?);
            Ok(Some((text, bare)))
        }
    }

    /// The remembered element's text with its formatting, rendered compactly (`richtext::render`).
    /// Walks the text by format runs (TextUnit_Format) and, inside a run whose attributes are still
    /// mixed, by character. Ok(None) when the element has no TextPattern. Never on a password field
    /// (the engine checks first; checked here again).
    pub fn rich_text(&self, main: Hwnd, key: &ElKey, label: &str) -> Result<Option<String>, String> {
        let el = self.live_el(main, key).ok_or("the element is not remembered: snapshot first")?;
        unsafe {
            if el.CurrentIsPassword().map(|b| b.as_bool()).unwrap_or(true) {
                return Err("refused: that is a password field".into());
            }
            let Ok(tp) = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) else {
                return Ok(None);
            };
            let doc = tp.DocumentRange().map_err(|e| format!("text range: {e}"))?;
            let e = |e: windows::core::Error| format!("text range: {e}");
            let runs = rich_runs(&doc).map_err(e)?;
            Ok(Some(crate::richtext::render(label, &runs, crate::richtext::local_now())))
        }
    }

    /// Subtree under one element: one BuildUpdatedCache call, then the value pass.
    fn read_under(&self, el: &IUIAutomationElement) -> Result<(Acquired, Vec<IUIAutomationElement>), String> {
        self.read_under_with(el, true)
    }

    /// `read_under`; `values`: also read Value.Value of fields that are not password fields.
    fn read_under_with(&self, el: &IUIAutomationElement, values: bool) -> Result<(Acquired, Vec<IUIAutomationElement>), String> {
        let start = Instant::now();
        let mut acq = Acquired::default();
        let mut els = Vec::new();
        let root = unsafe { el.BuildUpdatedCache(&self.req_subtree) }.map_err(|e| format!("subtree: {e}"))?;
        acq.call_us = start.elapsed().as_micros() as u64;
        acq.uia_calls = 1;
        self.walk_cached(&root, 0, &mut acq, &mut els, true);
        if values {
            self.fill_values(&root, &mut acq, &els);
        }
        acq.partial = acq.node_errors > 0 || acq.truncated.is_some();
        acq.total_us = start.elapsed().as_micros() as u64;
        Ok((acq, els))
    }

    /// Full read of `main` plus the `extra` top-level windows (owned dialogs, popups) whose root is not
    /// already in the main tree; their trees are appended one level below the main root.
    /// Remembers every uniquely keyed element for `refresh` and `act_live`.
    fn read_window_els(&self, main: Hwnd, extra: &[Hwnd], limits: Limits) -> Result<(Acquired, Vec<IUIAutomationElement>), String> {
        let start = Instant::now();
        let (mut acq, mut els) = self.acquire_inner(main, Strategy::Subtree, limits, true)?;
        for &x in extra {
            if x == main {
                continue;
            }
            match self.acquire_inner(x, Strategy::Subtree, limits, true) {
                Ok((a, e)) => {
                    acq.uia_calls += a.uia_calls;
                    acq.call_us += a.call_us;
                    let dup = a.nodes.first().is_some_and(|r| {
                        !r.runtime_id.is_empty()
                            && acq
                                .nodes
                                .iter()
                                .any(|n| n.runtime_id == r.runtime_id && n.control_type == r.control_type)
                    });
                    if dup {
                        continue;
                    }
                    acq.partial |= a.partial;
                    acq.node_errors += a.node_errors;
                    acq.nodes.extend(a.nodes.into_iter().map(|mut n| {
                        n.depth += 1;
                        n
                    }));
                    els.extend(e);
                }
                // A surface that closed meanwhile is simply not there; any other failure leaves a gap.
                Err(_) if win32::is_window(x) => {
                    acq.partial = true;
                    acq.node_errors += 1;
                }
                Err(_) => {}
            }
        }
        acq.total_us = start.elapsed().as_micros() as u64;
        self.remember(main, &acq.nodes, &els, true);
        Ok((acq, els))
    }

    /// `read_window_els` without the live elements.
    pub fn read_window(&self, main: Hwnd, extra: &[Hwnd], limits: Limits) -> Result<Acquired, String> {
        self.read_window_els(main, extra, limits).map(|(a, _)| a)
    }

    /// Reads one part of the window `main`. Ok(None) when `part` names an element that is not remembered.
    pub fn read_part(&self, main: Hwnd, part: &Part, limits: Limits) -> Result<Option<Acquired>, String> {
        let (acq, els) = match part {
            Part::Hwnd(h) => self.acquire_inner(*h, Strategy::Subtree, limits, true)?,
            Part::Key(k) => {
                let Some(el) = self.live_el(main, k) else { return Ok(None) };
                self.read_under(&el)?
            }
            Part::Context(k) => {
                let Some(el) = self.live_el(main, k) else { return Ok(None) };
                let (root, dialog) = self.context_of(main, &el)?;
                // Names, roles and capabilities only: the context never needs values (R4-2 speed).
                let (mut acq, els) = self.read_under_with(&root, false)?;
                acq.dialog = dialog;
                (acq, els)
            }
            Part::Ancestors(k) => {
                let Some(el) = self.live_el(main, k) else { return Ok(None) };
                return self.ancestors_of(&el).map(Some);
            }
            Part::Selected => return self.selected_in(main).map(Some),
        };
        self.remember(main, &acq.nodes, &els, false);
        Ok(Some(acq))
    }

    /// The elements of `main` whose SelectionItem.IsSelected is true: one FindAll call.
    pub(crate) fn selected_in(&self, main: Hwnd) -> Result<Acquired, String> {
        let start = Instant::now();
        let mut acq = Acquired::default();
        unsafe {
            let root = self
                .auto
                .ElementFromHandle(HWND(main as *mut core::ffi::c_void))
                .map_err(|e| format!("root: {e}"))?;
            let view = self.auto.ControlViewCondition().map_err(|e| e.to_string())?;
            let sel = self
                .auto
                .CreatePropertyCondition(UIA_SelectionItemIsSelectedPropertyId, &Var::boolean(true).0)
                .map_err(|e| e.to_string())?;
            let cond = self.auto.CreateAndCondition(&view, &sel).map_err(|e| e.to_string())?;
            acq.uia_calls = 1;
            if let Some(all) =
                opt(root.FindAllBuildCache(TreeScope_Descendants, &cond, &self.req_element)).map_err(|e| format!("selection: {e}"))?
            {
                for i in 0..all.Length().map_err(|e| e.to_string())? {
                    let e = all.GetElement(i).map_err(|e| e.to_string())?;
                    acq.nodes.push(self.extract(&e, 0));
                }
            }
        }
        acq.total_us = start.elapsed().as_micros() as u64;
        Ok(acq)
    }

    /// `el` and its ancestors up to the top-level root, nearest first. A failed parent read makes
    /// the chain partial.
    fn ancestors_of(&self, el: &IUIAutomationElement) -> Result<Acquired, String> {
        let start = Instant::now();
        let mut acq = Acquired::default();
        unsafe {
            let desktop = self.auto.GetRootElement().map_err(|e| e.to_string())?;
            let fresh = el.BuildUpdatedCache(&self.req_element).map_err(|e| format!("element: {e}"))?;
            acq.nodes.push(self.extract(&fresh, 0));
            let mut cur = fresh;
            // R6-10: the chain is complete only when the walk positively reached the desktop (or
            // the top of the tree). A failed comparison or a walk that ran out of steps leaves it
            // partial, so neither a click owner nor the passive drag fallback is taken from it.
            let mut reached = false;
            for _ in 0..24 {
                acq.uia_calls += 1;
                let p = match opt(self.walker.GetParentElementBuildCache(&cur, &self.req_element)) {
                    Ok(Some(p)) => p,
                    Ok(None) => {
                        reached = true;
                        break;
                    }
                    Err(_) => break,
                };
                match self.auto.CompareElements(&p, &desktop).map(|b| b.as_bool()) {
                    Ok(true) => {
                        reached = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
                acq.nodes.push(self.extract(&p, 0));
                cur = p;
            }
            acq.partial |= !reached;
        }
        acq.total_us = start.elapsed().as_micros() as u64;
        Ok(acq)
    }

    /// The form or dialog `el` sits in (`Part::Context`): its ancestors up to the top-level root,
    /// then the nearest window among them that is not the root (a dialog), else two levels up.
    fn context_of(&self, main: Hwnd, el: &IUIAutomationElement) -> Result<(IUIAutomationElement, bool), String> {
        unsafe {
            let desktop = self.auto.GetRootElement().map_err(|e| e.to_string())?;
            let mut chain: Vec<(IUIAutomationElement, i32)> = Vec::new();
            let mut cur = el.clone();
            // R6-3: the walk must positively reach the desktop (or the top of the tree). A failed
            // comparison, an unreadable ancestor role or a walk that runs out of steps is unknown
            // context, never a complete one: the caller then asks before a submission.
            let mut reached = false;
            for _ in 0..32 {
                let p = match opt(self.walker.GetParentElementBuildCache(&cur, &self.req_element)) {
                    Ok(Some(p)) => p,
                    Ok(None) => {
                        reached = true;
                        break;
                    }
                    Err(e) => return Err(format!("parent: {e}")),
                };
                let is_desktop = self.auto.CompareElements(&p, &desktop).map(|b| b.as_bool());
                #[cfg(feature = "test-control")]
                let is_desktop = if std::env::var_os("SKYCLIMB_TEST_FAIL_CONTEXT_COMPARE").is_some() {
                    Err(windows::core::Error::from_hresult(windows::core::HRESULT(0x8000_4005u32 as i32)))
                } else {
                    is_desktop
                };
                match is_desktop {
                    Ok(true) => {
                        reached = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(e) => return Err(format!("context: comparing an ancestor with the desktop failed: {e}")),
                }
                let ct = p
                    .CachedControlType()
                    .map(|c| c.0)
                    .map_err(|e| format!("context: an ancestor's control type could not be read: {e}"))?;
                chain.push((p.clone(), ct));
                cur = p;
            }
            if !reached {
                return Err("context: the ancestors were not walked to the desktop within the limit".into());
            }
            // The last ancestor is the top-level root; a window below it is a dialog or a modal surface.
            let below_root = chain.len().saturating_sub(1);
            if let Some((d, _)) = chain[..below_root].iter().find(|(_, ct)| *ct == UIA_WindowControlTypeId.0) {
                return Ok((d.clone(), true));
            }
            // The top-level root itself is a dialog when it is another window than `main` (an owned
            // dialog), a dialog class, or an owned window.
            if let Some((root, _)) = chain.last() {
                let rh = root.CurrentNativeWindowHandle().map(|h| h.0 as Hwnd).unwrap_or(0);
                if rh == 0 || rh != main || win32::class_name(rh) == "#32770" || win32::owner(rh) != 0 {
                    return Ok((root.clone(), true));
                }
            }
            match chain.get(1).or(chain.first()) {
                Some((f, _)) => Ok((f.clone(), false)),
                None => Ok((el.clone(), false)),
            }
        }
    }

    /// Current state of one remembered element: one or two cross-process calls.
    pub fn refresh(&self, main: Hwnd, key: &ElKey) -> Fresh {
        match self.live_el(main, key) {
            None => Fresh::NotCached,
            Some(el) => self.refresh_el(&el, key),
        }
    }

    fn refresh_el(&self, el: &IUIAutomationElement, key: &ElKey) -> Fresh {
        unsafe {
            match el.BuildUpdatedCache(&self.req_element) {
                Ok(u) => {
                    let mut n = self.extract(&u, 0);
                    if n.runtime_id != key.0 || n.control_type != key.1 {
                        return Fresh::Gone;
                    }
                    // Same password rule as a full read: the value only if this response says IsPassword is false.
                    if n.has_value
                        && !n.password
                        && let Ok(v) = u.BuildUpdatedCache(&self.req_value)
                    {
                        n.value = value_if_not_password(&v);
                    }
                    Fresh::Node(n)
                }
                Err(e) if e.code().0 as u32 == UIA_E_ELEMENTNOTAVAILABLE => Fresh::Gone,
                Err(e) => Fresh::Error(e.to_string()),
            }
        }
    }

    fn live_el(&self, main: Hwnd, key: &ElKey) -> Option<IUIAutomationElement> {
        self.live.borrow().get(&main)?.get(key)?.clone()
    }

    /// Keeps the live element of every uniquely keyed node. `replace` drops what was remembered for `main`.
    fn remember(&self, main: Hwnd, nodes: &[Node], els: &[IUIAutomationElement], replace: bool) {
        if nodes.len() != els.len() {
            return;
        }
        let mut fresh: HashMap<ElKey, Option<IUIAutomationElement>> = HashMap::with_capacity(nodes.len());
        for (n, el) in nodes.iter().zip(els) {
            if n.runtime_id.is_empty() {
                continue;
            }
            fresh
                .entry((n.runtime_id.clone(), n.control_type))
                .and_modify(|e| *e = None)
                .or_insert_with(|| Some(el.clone()));
        }
        let mut live = self.live.borrow_mut();
        live.retain(|h, _| win32::is_window(*h));
        let m = live.entry(main).or_default();
        if replace {
            *m = fresh;
        } else {
            m.extend(fresh);
        }
    }

    fn dispatch(&self, el: &IUIAutomationElement, p: Pattern) -> Dispatch {
        fn get<T: Interface>(el: &IUIAutomationElement, id: UIA_PATTERN_ID, name: &str) -> Result<T, String> {
            unsafe { el.GetCurrentPatternAs::<T>(id) }.map_err(|_| format!("{name} pattern not available"))
        }
        // Resolve the pattern interface first: a failure here means nothing was sent.
        enum Call {
            Invoke(IUIAutomationInvokePattern),
            Toggle(IUIAutomationTogglePattern),
            Select(IUIAutomationSelectionItemPattern),
            Expand(IUIAutomationExpandCollapsePattern, bool),
            SetValue(IUIAutomationValuePattern, String),
            Focus,
            ScrollItem(IUIAutomationScrollItemPattern),
            Scroll(IUIAutomationScrollPattern, ScrollDir),
        }
        let call = match &p {
            Pattern::Invoke => get(el, UIA_InvokePatternId, "Invoke").map(Call::Invoke),
            Pattern::Toggle => get(el, UIA_TogglePatternId, "Toggle").map(Call::Toggle),
            Pattern::Select => get(el, UIA_SelectionItemPatternId, "SelectionItem").map(Call::Select),
            Pattern::Expand => get(el, UIA_ExpandCollapsePatternId, "ExpandCollapse").map(|x| Call::Expand(x, true)),
            Pattern::Collapse => get(el, UIA_ExpandCollapsePatternId, "ExpandCollapse").map(|x| Call::Expand(x, false)),
            Pattern::SetValue(v) => {
                get::<IUIAutomationValuePattern>(el, UIA_ValuePatternId, "Value").and_then(|vp| match unsafe { vp.CurrentIsReadOnly() } {
                    Ok(ro) if !ro.as_bool() => Ok(Call::SetValue(vp, v.clone())),
                    Ok(_) => Err("element is read-only".into()),
                    Err(e) => Err(format!("IsReadOnly unreadable: {e}")),
                })
            }
            Pattern::Focus => Ok(Call::Focus),
            Pattern::ScrollIntoView => get(el, UIA_ScrollItemPatternId, "ScrollItem").map(Call::ScrollItem),
            Pattern::Scroll(d) => get(el, UIA_ScrollPatternId, "Scroll").map(|x| Call::Scroll(x, *d)),
        };
        let call = match call {
            Ok(c) => c,
            Err(why) => return Dispatch::NotSent(why),
        };
        // A test build can make getting the pattern slow, so a check can trip STOP meanwhile.
        #[cfg(feature = "test-control")]
        if let Some(ms) = std::env::var("SKYCLIMB_TEST_PATTERN_DELAY_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
        // R3-3B: the last thing before the COM call. Getting the pattern can take seconds in a slow
        // app; a stop (or a stop and a resume) in that time keeps the call from going out.
        match STOP_BOUND.with(|b| b.get()) {
            Some(expect) if crate::stopcell::ok(expect) => {}
            Some(expect) => return Dispatch::NotSent(crate::stopcell::refusal(expect)),
            None => return Dispatch::NotSent("this call is not bound to a stop generation, so nothing was sent".into()),
        }
        let t = Instant::now();
        let r = unsafe {
            match &call {
                Call::Invoke(x) => x.Invoke(),
                Call::Toggle(x) => x.Toggle(),
                Call::Select(x) => x.Select(),
                Call::Expand(x, true) => x.Expand(),
                Call::Expand(x, false) => x.Collapse(),
                Call::SetValue(x, v) => x.SetValue(&BSTR::from(v.as_str())),
                Call::Focus => el.SetFocus(),
                Call::ScrollItem(x) => x.ScrollIntoView(),
                Call::Scroll(x, d) => {
                    let (no, inc, dec) = (ScrollAmount_NoAmount, ScrollAmount_LargeIncrement, ScrollAmount_LargeDecrement);
                    match d {
                        ScrollDir::Up => x.Scroll(no, dec),
                        ScrollDir::Down => x.Scroll(no, inc),
                        ScrollDir::Left => x.Scroll(dec, no),
                        ScrollDir::Right => x.Scroll(inc, no),
                        ScrollDir::Top => x.SetScrollPercent(UIA_ScrollPatternNoScroll, 0.0),
                        ScrollDir::Bottom => x.SetScrollPercent(UIA_ScrollPatternNoScroll, 100.0),
                    }
                }
            }
        };
        Dispatch::Sent {
            pattern: p,
            result: r.map_err(|e| (call_error(&e), proves_nothing(&e))),
            dispatch_us: t.elapsed().as_micros() as u64,
        }
    }

    // -----------------------------------------------------------------------
    // Actions (mutate-demo). UIA patterns only: no SendInput, no mouse.
    // -----------------------------------------------------------------------

    fn root(&self, h: Hwnd) -> windows::core::Result<IUIAutomationElement> {
        unsafe { self.auto.ElementFromHandle(HWND(h as *mut core::ffi::c_void)) }
    }

    fn find_first(&self, h: Hwnd, prop: UIA_PROPERTY_ID, value: &Var) -> windows::core::Result<Option<IUIAutomationElement>> {
        unsafe {
            let root = self.root(h)?;
            let cond = self.auto.CreatePropertyCondition(prop, &value.0)?;
            opt(root.FindFirst(TreeScope_Descendants, &cond))
        }
    }

    /// Sets text in the main editor of a Notepad window and reads it back.
    pub fn set_text_and_verify(&self, h: Hwnd, text: &str, settle_limit: Duration) -> TextReport {
        let mut r = TextReport::default();
        unsafe {
            let t = Instant::now();
            let mut target = None;
            for ct in [UIA_DocumentControlTypeId, UIA_EditControlTypeId] {
                match self.find_first(h, UIA_ControlTypePropertyId, &Var::i4(ct.0)) {
                    Ok(Some(e)) => {
                        r.target_role = if ct == UIA_DocumentControlTypeId { "document" } else { "edit" };
                        target = Some(e);
                        break;
                    }
                    Ok(None) => {}
                    Err(e) => r.notes.push(format!("find {}: {e}", ct.0)),
                }
            }
            r.find_us = t.elapsed().as_micros() as u64;
            let Some(el) = target else {
                r.outcome = "failed";
                r.notes.push("no document/edit element found".into());
                return r;
            };
            let value_pat: Option<IUIAutomationValuePattern> = el.GetCurrentPatternAs(UIA_ValuePatternId).ok();
            let legacy_pat: Option<IUIAutomationLegacyIAccessiblePattern> = el.GetCurrentPatternAs(UIA_LegacyIAccessiblePatternId).ok();
            let text_pat: Option<IUIAutomationTextPattern> = el.GetCurrentPatternAs(UIA_TextPatternId).ok();
            r.patterns = format!(
                "value={} legacy={} text={}",
                value_pat.is_some(),
                legacy_pat.is_some(),
                text_pat.is_some()
            );

            let fg_before = win32::foreground();
            let t = Instant::now();
            let dispatched = if let Some(vp) = value_pat
                .as_ref()
                .filter(|vp| !vp.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true))
            {
                r.route = "ValuePattern.SetValue";
                vp.SetValue(&BSTR::from(text))
            } else if let Some(lp) = legacy_pat.as_ref() {
                r.route = "LegacyIAccessible.SetValue";
                let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                lp.SetValue(PCWSTR(w.as_ptr()))
            } else {
                r.route = "none";
                Err(windows::core::Error::from_hresult(E_NOTIMPL))
            };
            r.dispatch_us = t.elapsed().as_micros() as u64;
            let fg_after = win32::foreground();
            r.foreground = foreground_note(h, fg_before, fg_after);
            if let Err(e) = dispatched {
                r.outcome = if r.route == "none" || proves_nothing(&e) {
                    "failed"
                } else {
                    "unknown"
                };
                r.notes.push(format!("dispatch: {e}"));
                return r;
            }
            r.outcome = "dispatched";

            // Settle + verify: poll the readback until it matches or the limit passes.
            let read = || -> Option<String> {
                if let Some(vp) = value_pat.as_ref()
                    && let Ok(v) = vp.CurrentValue()
                {
                    return Some(bstr_string(&v));
                }
                if let Some(tp) = text_pat.as_ref()
                    && let Ok(v) = tp.DocumentRange().and_then(|rg| rg.GetText(-1))
                {
                    return Some(bstr_string(&v));
                }
                legacy_pat.as_ref().and_then(|lp| lp.CurrentValue().ok()).map(|v| bstr_string(&v))
            };
            let settle_start = Instant::now();
            loop {
                let t = Instant::now();
                let got = read();
                r.verify_us = t.elapsed().as_micros() as u64;
                r.readbacks += 1;
                if got.as_deref().map(normalize_newlines) == Some(normalize_newlines(text)) {
                    r.outcome = "verified";
                    break;
                }
                if settle_start.elapsed() >= settle_limit {
                    r.notes.push(format!(
                        "readback mismatch after {} reads (len {:?})",
                        r.readbacks,
                        got.map(|g| g.len())
                    ));
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            r.settle_us = settle_start.elapsed().as_micros() as u64;
        }
        r
    }

    /// Answers "Don't save" only on a prompt that names our scratch file.
    ///
    /// Candidates are elements (outside any tab item) whose Name contains `stem`. From each,
    /// walk up to the nearest ancestor below the window root that holds exactly one "Don't save"
    /// button and no tab items: that ancestor is the prompt for our file. Anything else is left alone.
    /// Names are compared here and never returned.
    pub fn dismiss_scratch_prompt(&self, h: Hwnd, stem: &str) -> Result<bool, String> {
        unsafe {
            let root = self.root(h).map_err(|e| e.to_string())?;
            let all = opt(root.FindAllBuildCache(
                TreeScope_Descendants,
                &self.auto.ControlViewCondition().map_err(|e| e.to_string())?,
                &self.req_element,
            ))
            .map_err(|e| e.to_string())?;
            let Some(all) = all else { return Ok(false) };
            let tab_cond = self
                .auto
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &Var::i4(UIA_TabItemControlTypeId.0).0)
                .map_err(|e| e.to_string())?;
            let button_cond = self
                .auto
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &Var::i4(UIA_ButtonControlTypeId.0).0)
                .map_err(|e| e.to_string())?;
            let len = all.Length().unwrap_or(0);
            for i in 0..len {
                let Ok(el) = all.GetElement(i) else { continue };
                let name = el.CachedName().map(|s| bstr_string(&s)).unwrap_or_default();
                if !name.contains(stem) || el.CachedControlType().map(|c| c.0).unwrap_or(0) == UIA_TabItemControlTypeId.0 {
                    continue;
                }
                let mut cur = el.clone();
                for _ in 0..8 {
                    let Ok(Some(parent)) = opt(self.walker.GetParentElement(&cur)) else {
                        break;
                    };
                    if self.auto.CompareElements(&parent, &root).map(|b| b.as_bool()).unwrap_or(true) {
                        break;
                    }
                    if parent.CurrentControlType().map(|c| c.0).unwrap_or(0) == UIA_TabItemControlTypeId.0 {
                        break; // inside a tab label
                    }
                    if opt(parent.FindFirst(TreeScope_Descendants, &tab_cond)).ok().flatten().is_some() {
                        break; // ancestor too broad: it contains the tab strip
                    }
                    let mut dont_save = Vec::new();
                    if let Ok(Some(btns)) = opt(parent.FindAll(TreeScope_Descendants, &button_cond)) {
                        for j in 0..btns.Length().unwrap_or(0) {
                            if let Ok(b) = btns.GetElement(j)
                                && let Ok(n) = b.CurrentName()
                                && is_dont_save(&bstr_string(&n))
                            {
                                dont_save.push(b);
                            }
                        }
                    }
                    match dont_save.as_slice() {
                        [] => cur = parent,
                        [b] => {
                            let ok = b
                                .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                                .and_then(|p| p.Invoke())
                                .is_ok();
                            return Ok(ok);
                        }
                        _ => break,
                    }
                }
            }
            Ok(false)
        }
    }

    /// Notepad tabs: (tab count, the tab whose name starts with `prefix` if any, and whether it is selected).
    /// Tab names are compared here and never returned, so the owner's restored tabs stay unseen.
    fn notepad_tabs(&self, h: Hwnd, prefix: &str) -> windows::core::Result<(i32, Option<IUIAutomationElement>, bool)> {
        unsafe {
            let root = self.root(h)?;
            let cond = self
                .auto
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &Var::i4(UIA_TabItemControlTypeId.0).0)?;
            let Some(tabs) = opt(root.FindAll(TreeScope_Descendants, &cond))? else {
                return Ok((0, None, false));
            };
            let n = tabs.Length()?;
            for i in 0..n {
                let tab = tabs.GetElement(i)?;
                if String::from_utf16_lossy(&tab.CurrentName()?).starts_with(prefix) {
                    let sel = Var(tab.GetCurrentPropertyValue(UIA_SelectionItemIsSelectedPropertyId)?)
                        .as_bool()
                        .unwrap_or(false);
                    return Ok((n, Some(tab), sel));
                }
            }
            Ok((n, None, false))
        }
    }

    /// Returns (tab count, our tab present, our tab selected).
    pub fn notepad_tab_state(&self, h: Hwnd, prefix: &str) -> Result<(i32, bool, bool), String> {
        self.notepad_tabs(h, prefix)
            .map(|(n, t, s)| (n, t.is_some(), s))
            .map_err(|e| e.to_string())
    }

    /// Writes only if the selected tab is ours (checked immediately before the write).
    pub fn notepad_guarded_set(&self, h: Hwnd, prefix: &str, text: &str, settle_limit: Duration) -> Result<TextReport, String> {
        match self.notepad_tabs(h, prefix) {
            Ok((_, Some(_), true)) => Ok(self.set_text_and_verify(h, text, settle_limit)),
            Ok((n, ours, _)) => Err(format!(
                "refusing to write: our scratch tab is {} ({} tabs in window)",
                if ours.is_some() { "not selected" } else { "missing" },
                n
            )),
            Err(e) => Err(format!("tab check failed: {e}")),
        }
    }

    /// Invokes "Close Tab" inside our own tab, then answers "Don't save" only on a prompt that
    /// names our scratch file (`stem`). Returns true once no tab with `prefix` is left (or the window is gone).
    pub fn notepad_close_tab(&self, h: Hwnd, prefix: &str, stem: &str) -> Result<bool, String> {
        unsafe {
            let (_, tab, _) = self.notepad_tabs(h, prefix).map_err(|e| e.to_string())?;
            let Some(tab) = tab else { return Ok(true) };
            let cond = self
                .auto
                .CreatePropertyCondition(UIA_NamePropertyId, &Var::bstr("Close Tab").0)
                .map_err(|e| e.to_string())?;
            let btn = opt(tab.FindFirst(TreeScope_Descendants, &cond))
                .map_err(|e| e.to_string())?
                .ok_or("no Close Tab button in our tab")?;
            btn.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .and_then(|p| p.Invoke())
                .map_err(|e| format!("Close Tab invoke: {e}"))?;
            let start = Instant::now();
            let mut prompted = false;
            while start.elapsed() < Duration::from_secs(3) {
                thread::sleep(Duration::from_millis(100));
                if !win32::is_window(h) {
                    return Ok(true);
                }
                match self.notepad_tabs(h, prefix) {
                    Ok((_, None, _)) => return Ok(true),
                    _ if !prompted => prompted = self.dismiss_scratch_prompt(h, stem).unwrap_or(false),
                    _ => {}
                }
            }
            Ok(false)
        }
    }

    /// Invoke buttons by AutomationId in order, then read the Name of `result_id`.
    /// Stops at the first failed lookup or dispatch; the result must equal `expect` exactly
    /// (after removing Calculator's "Display is" prefix and surrounding space).
    pub fn invoke_sequence(&self, h: Hwnd, ids: &[&str], result_id: &str, expect: &str, settle_limit: Duration) -> InvokeReport {
        let mut r = InvokeReport::default();
        unsafe {
            for id in ids {
                let t = Instant::now();
                let found = self.find_first(h, UIA_AutomationIdPropertyId, &Var::bstr(id));
                let find_us = t.elapsed().as_micros() as u64;
                let el = match found {
                    Ok(Some(e)) => e,
                    other => {
                        r.steps.push(InvokeStep {
                            id: id.to_string(),
                            find_us,
                            dispatch_us: 0,
                            ok: false,
                            foreground: "n/a".into(),
                            error: Some(match other {
                                Err(e) => e.to_string(),
                                _ => "not found".into(),
                            }),
                        });
                        r.outcome = "failed";
                        return r;
                    }
                };
                let fg_before = win32::foreground();
                let t = Instant::now();
                let pat = el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId);
                let (res, sent) = match pat {
                    Ok(p) => (p.Invoke(), true),
                    Err(e) => (Err(e), false),
                };
                let dispatch_us = t.elapsed().as_micros() as u64;
                let fg_after = win32::foreground();
                let failed = res
                    .as_ref()
                    .err()
                    .map(|e| if sent && !proves_nothing(e) { "unknown" } else { "failed" });
                r.steps.push(InvokeStep {
                    id: id.to_string(),
                    find_us,
                    dispatch_us,
                    ok: res.is_ok(),
                    foreground: foreground_note(h, fg_before, fg_after),
                    error: res.err().map(|e| e.to_string()),
                });
                if let Some(outcome) = failed {
                    r.outcome = outcome;
                    return r;
                }
            }
            r.outcome = "dispatched";
            let settle_start = Instant::now();
            loop {
                let t = Instant::now();
                let name = self
                    .find_first(h, UIA_AutomationIdPropertyId, &Var::bstr(result_id))
                    .ok()
                    .flatten()
                    .and_then(|e| e.CurrentName().ok())
                    .map(|b| bstr_string(&b));
                r.verify_us = t.elapsed().as_micros() as u64;
                r.readbacks += 1;
                if let Some(n) = &name {
                    r.result_text = n.clone();
                    if calculator_display(n) == expect {
                        r.outcome = "verified";
                        break;
                    }
                }
                if settle_start.elapsed() >= settle_limit {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            r.settle_us = settle_start.elapsed().as_micros() as u64;
        }
        r
    }
}

/// What `Uia::element_at` found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pointed {
    /// The top-level window under the point.
    pub top: Hwnd,
    /// The element under the point, then its ancestors, nearest first.
    pub chain: Vec<Node>,
    /// Found by searching windows rather than by hit testing (over the overlay, or a covered test point).
    pub searched: bool,
}

/// A SAFEARRAY of doubles (left, top, width, height per rect) to rects; the array is destroyed.
fn doubles_to_rects(sa: *mut SAFEARRAY) -> Vec<[i32; 4]> {
    let mut out = Vec::new();
    if sa.is_null() {
        return out;
    }
    unsafe {
        let n = match (SafeArrayGetLBound(sa, 1), SafeArrayGetUBound(sa, 1)) {
            (Ok(lo), Ok(hi)) if hi >= lo && SafeArrayGetDim(sa) == 1 => (hi - lo + 1) as usize,
            _ => 0,
        };
        let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
        if n > 0 && n <= 4 * 1024 && SafeArrayAccessData(sa, &mut data).is_ok() {
            let lock = ArrayLock(sa);
            if !data.is_null() {
                // SAFETY: a one-dimensional array of n doubles (VT_R8), locked until `lock` drops.
                let v = std::slice::from_raw_parts(data as *const f64, n);
                for q in v.as_chunks::<4>().0 {
                    let (l, t) = (q[0].round() as i32, q[1].round() as i32);
                    out.push([l, t, l + q[2].round() as i32, t + q[3].round() as i32]);
                }
            }
            drop(lock);
        }
        let _ = windows::Win32::System::Ole::SafeArrayDestroy(sa);
    }
    out
}

/// Up to this many value-capable elements, values are fetched one element at a time. Measured on
/// the guide's test window (156 nodes, 8 values): 8 element calls cost less than one filtered
/// subtree call, which walks the whole tree again.
const PER_ELEMENT_VALUES: usize = 64;

/// The cached value, only if the same response says IsPassword is false.
fn value_if_not_password(el: &IUIAutomationElement) -> Option<String> {
    let not_password = unsafe { el.CachedIsPassword() }.map(|x| !x.as_bool()).unwrap_or(false);
    if !not_password {
        return None;
    }
    Some(cached(el, UIA_ValueValuePropertyId).and_then(|v| v.as_string()).unwrap_or_default())
}

fn is_dont_save(name: &str) -> bool {
    name.replace('\u{2019}', "'").eq_ignore_ascii_case("don't save")
}

pub fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// "Display is 5" -> "5". Other text is only trimmed.
pub fn calculator_display(name: &str) -> &str {
    let t = name.trim();
    t.strip_prefix("Display is").map(str::trim).unwrap_or(t)
}

fn foreground_note(ours: Hwnd, before: Hwnd, after: Hwnd) -> String {
    match (before == ours, after == ours) {
        (false, true) => "pulled to foreground".into(),
        (true, true) => "already foreground (inconclusive)".into(),
        (false, false) => "not activated".into(),
        (true, false) => "lost foreground".into(),
    }
}

#[derive(Debug, Clone, Default)]
pub struct TextReport {
    pub target_role: &'static str,
    pub patterns: String,
    pub route: &'static str,
    pub outcome: &'static str,
    pub find_us: u64,
    pub dispatch_us: u64,
    pub settle_us: u64,
    pub verify_us: u64,
    pub readbacks: u32,
    pub foreground: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct InvokeStep {
    pub id: String,
    pub find_us: u64,
    pub dispatch_us: u64,
    pub ok: bool,
    pub foreground: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct InvokeReport {
    pub steps: Vec<InvokeStep>,
    pub outcome: &'static str,
    pub result_text: String,
    pub settle_us: u64,
    pub verify_us: u64,
    pub readbacks: u32,
}

// ---------------------------------------------------------------------------
// Dedicated UIA thread
// ---------------------------------------------------------------------------

type Job = Box<dyn FnOnce(&Uia) + Send>;

/// Calls CoUninitialize when the UIA thread leaves, on every path after a successful CoInitializeEx.
struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

const STARTUP_LIMIT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct Worker {
    tx: Sender<Job>,
}

#[derive(Debug)]
pub enum RunError {
    Timeout,
    WorkerGone,
    /// The user stopped while the call was in flight; the worker process was killed.
    Stopped,
}

/// Runs `f` with a UIA client on the calling thread (the worker process's main thread), after COM
/// is initialised as MTA. COM is uninitialised when `f` returns.
pub fn run_here<R>(connection_ms: u32, transaction_ms: u32, f: impl FnOnce(&Uia) -> R) -> Result<R, String> {
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
        .ok()
        .map_err(|e| format!("CoInitializeEx: {e}"))?;
    let _com = ComGuard;
    let uia = Uia::new(connection_ms, transaction_ms)?;
    let r = f(&uia);
    drop(uia);
    Ok(r)
}

impl Worker {
    /// Starts the UIA thread. Fails if COM or the UIA client is not ready within 10 s.
    pub fn spawn(connection_ms: u32, transaction_ms: u32) -> Result<Worker, String> {
        let (tx, rx): (Sender<Job>, Receiver<Job>) = channel();
        let (ready_tx, ready_rx) = channel::<Result<(), String>>();
        thread::Builder::new()
            .name("uia".into())
            .spawn(move || {
                if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok() {
                    let _ = ready_tx.send(Err(format!("CoInitializeEx: {e}")));
                    return;
                }
                let _com = ComGuard;
                let uia = match Uia::new(connection_ms, transaction_ms) {
                    Ok(u) => {
                        let _ = ready_tx.send(Ok(()));
                        u
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                while let Ok(job) = rx.recv() {
                    job(&uia);
                }
                drop(uia);
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv_timeout(STARTUP_LIMIT) {
            Ok(r) => r?,
            Err(RecvTimeoutError::Timeout) => return Err("UIA thread did not start within 10 s".into()),
            Err(RecvTimeoutError::Disconnected) => return Err("UIA thread exited during startup".into()),
        }
        Ok(Worker { tx })
    }

    /// Runs `f` on the UIA thread. On timeout the caller should drop this worker and spawn a new one:
    /// the old thread stays parked inside the hung COM call and is abandoned, and a job it was running
    /// may still complete later.
    pub fn run<R: Send + 'static>(&self, timeout: Duration, f: impl FnOnce(&Uia) -> R + Send + 'static) -> Result<R, RunError> {
        let (rtx, rrx) = channel();
        self.tx
            .send(Box::new(move |u: &Uia| {
                let _ = rtx.send(f(u));
            }))
            .map_err(|_| RunError::WorkerGone)?;
        match rrx.recv_timeout(timeout) {
            Ok(r) => Ok(r),
            Err(RecvTimeoutError::Timeout) => Err(RunError::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(RunError::WorkerGone),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_denied_says_why_and_what_lifts_it() {
        let t = pattern_error_text(true, "Access is denied. (0x80070005)");
        assert!(
            t.contains("runs as administrator") && t.contains("starting skyclimb as administrator"),
            "{t}"
        );
        assert_eq!(pattern_error_text(false, "Operation not supported"), "Operation not supported");
        assert!(proves_nothing(&windows::core::Error::from(E_ACCESSDENIED)));
    }

    #[test]
    fn display_normalization() {
        assert_eq!(calculator_display("Display is 5"), "5");
        assert_eq!(calculator_display("Display is 15"), "15");
        assert_ne!(calculator_display("Display is 15"), "5");
        assert!(is_dont_save("Don\u{2019}t save"));
        assert!(!is_dont_save("Save"));
    }
}
