//! UI Automation client: lives on one dedicated MTA thread (`Worker`).
//! COM objects never leave that thread; callers get plain `Node` data back.

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, HWND};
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
#[derive(Debug, Clone, Default)]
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

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub node_budget: usize,
    pub deadline: Duration,
}

#[derive(Debug, Clone, Default)]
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
        }
    }
}

#[derive(Debug)]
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
];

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
            })
        }
    }

    fn extract(&self, el: &IUIAutomationElement, depth: u16) -> Node {
        unsafe {
            let b = |id| cached(el, id).and_then(|v| v.as_bool()).unwrap_or(false);
            let mut n = Node {
                depth,
                control_type: el.CachedControlType().map(|c| c.0).unwrap_or(0),
                name: el.CachedName().map(|s| bstr_string(&s)).unwrap_or_default(),
                automation_id: el.CachedAutomationId().map(|s| bstr_string(&s)).unwrap_or_default(),
                enabled: el.CachedIsEnabled().map(|x| x.as_bool()).unwrap_or(true),
                offscreen: el.CachedIsOffscreen().map(|x| x.as_bool()).unwrap_or(false),
                // Fail closed: an unreadable IsPassword counts as a password field.
                password: el.CachedIsPassword().map(|x| x.as_bool()).unwrap_or(true),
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
                ..Default::default()
            };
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

    /// Fresh subtree read, resolve (RuntimeId, ControlType) to exactly one element, let `decide`
    /// pick the pattern from its current state, run `before` (the on-screen pointer), then make that one
    /// pattern call. Never falls back.
    pub fn act<H>(
        &self,
        h: Hwnd,
        runtime_id: &[i32],
        control_type: i32,
        limits: Limits,
        decide: impl FnOnce(&Node) -> Result<Pattern, String>,
        before: impl FnOnce(&Node) -> H,
    ) -> Result<ActRead<H>, String> {
        let (pre, els) = self.acquire_inner(h, Strategy::Subtree, limits, true)?;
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
                let d = match (decide(&node), els.get(*i)) {
                    (Err(why), _) => Dispatch::NotSent(why),
                    (Ok(_), None) => Dispatch::NotSent("no live element for the match".into()),
                    (Ok(p), Some(el)) => {
                        hook = Some(before(&node));
                        self.dispatch(el, p)
                    }
                };
                (Some(node), d)
            }
            many => (None, Dispatch::Ambiguous(many.len())),
        };
        Ok(ActRead { pre, node, dispatch, hook })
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
        };
        let call = match call {
            Ok(c) => c,
            Err(why) => return Dispatch::NotSent(why),
        };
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
            }
        };
        Dispatch::Sent {
            pattern: p,
            result: r.map_err(|e| (e.to_string(), proves_nothing(&e))),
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

/// Up to this many value-capable elements, values are fetched one element at a time.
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
    fn display_normalization() {
        assert_eq!(calculator_display("Display is 5"), "5");
        assert_eq!(calculator_display("Display is 15"), "15");
        assert_ne!(calculator_display("Display is 15"), "5");
        assert!(is_dont_save("Don\u{2019}t save"));
        assert!(!is_dont_save("Save"));
    }
}
