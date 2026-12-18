//! Approval safeguard for consequential steps, enforced in the engine.
//!
//! A step is classified right before dispatch, against what it will actually do: the element's fresh
//! state (role, name, password flag), the chord the input crate flags, and a little context (the window
//! title for unsaved-changes markers, the window's buttons for Enter in a form, and the texts and
//! buttons of the dialog the element sits in). A window-level key press is classified against the
//! element that has keyboard focus. A matching step is not sent: the tool returns
//! `NEEDS_APPROVAL id=aN` and the engine sends the request, built from its own fields, to the voice
//! pop-up on the control pipe; the user decides there or with two hotkeys verified as real keyboard
//! input. An approval is bound to the exact window (hwnd, pid, process start), element (RuntimeId and
//! control type), its name and role, op, value, drop target, dialog context and the stop generation;
//! it expires after [`EXPIRY`], is used once, is revoked by a stop, and any difference on retry voids
//! it. The pattern tables are data with tests below: false asks are fine, false passes are not.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use skyclimb_input::Consequence;

use crate::outline::Key;
use crate::session::WinId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// "Only the dangerous ones": ask for consequential steps.
    Ask,
    /// "Never": nothing is asked or refused, except skyclimb's own control chords. Password values
    /// are still never read back, and skyclimb's own windows are fenced elsewhere.
    Bypass,
    /// "Always": ask also for launching apps, typing, shortcuts and paste.
    Strict,
}

/// What the user's own request said about the clipboard, as the pop-up passes it on
/// (`set_request_words`): 0 when no words reached the engine, 1 when the request mentions copying
/// or pasting, 2 when it does not.
static REQUEST_CLIPBOARD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The user's words for the task now running (from the pop-up). Only whether they mention the
/// clipboard is kept: at "Only the dangerous ones" a paste then runs without a question.
/// Called by the control pipe's `request` message once serve.rs passes the pop-up's words on.
#[allow(dead_code)]
pub fn set_request_words(words: &str) {
    let v = if mentions_clipboard(words) { 1 } else { 2 };
    REQUEST_CLIPBOARD.store(v, std::sync::atomic::Ordering::SeqCst);
}

/// No words for the running task (a new session, or the pop-up does not send them).
#[allow(dead_code)]
pub fn clear_request_words() {
    REQUEST_CLIPBOARD.store(0, std::sync::atomic::Ordering::SeqCst);
}

/// Whether the user's request asked for pasting or copying: None when no words reached the engine.
pub fn paste_wanted() -> Option<bool> {
    match REQUEST_CLIPBOARD.load(std::sync::atomic::Ordering::SeqCst) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// Words that mean the user asked for the clipboard: paste, copy, cut, clipboard, and the paste
/// names of the table in other languages.
pub fn mentions_clipboard(text: &str) -> bool {
    let ws = words(text);
    ws.iter().any(|w| {
        w.starts_with("paste")
            || w.starts_with("copy")
            || w.starts_with("copie")
            || w.starts_with("clipboard")
            || w == "cut"
            || w == "kopieren"
            || w == "copiar"
            || w == "copia"
    }) || paste_name(text)
}

impl Mode {
    pub fn parse(s: &str) -> Result<Mode, String> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "ask" => Mode::Ask,
            "bypass" => Mode::Bypass,
            "strict" => Mode::Strict,
            o => return Err(format!("unknown approvals mode {o:?} (ask, bypass, strict)")),
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Ask => "ask",
            Mode::Bypass => "bypass",
            Mode::Strict => "strict",
        }
    }
}

/// One entry of the name table. `whole`: the word must match exactly; otherwise a word that starts
/// with it matches too ("send" catches "sending", "sender"). Multi-word entries match consecutive words.
struct Pat {
    words: &'static str,
    whole: bool,
}

const fn p(words: &'static str) -> Pat {
    Pat { words, whole: false }
}
const fn w(words: &'static str) -> Pat {
    Pat { words, whole: true }
}

/// Element names that make a click (or check, select, invoke) consequential.
const NAMES: &[Pat] = &[
    p("send"),
    p("resend"),
    p("submit"),
    w("post"),
    w("repost"),
    p("publish"),
    w("pay"),
    p("payment"),
    p("buy"),
    p("purchase"),
    w("place order"),
    w("confirm order"),
    p("checkout"),
    w("check out"),
    p("delete"),
    p("remove"),
    p("erase"),
    w("format"),
    p("uninstall"),
    w("sign out"),
    w("log out"),
    w("logout"),
    w("signout"),
    w("log off"),
    p("discard"),
    w("don't save"),
    w("dont save"),
    w("do not save"),
    w("empty recycle bin"),
    w("empty trash"),
    p("transfer"),
    w("share"),
    w("wipe"),
    p("reset"),
    p("factory reset"),
    // German, French, Spanish, Portuguese, Italian, Dutch, Polish, Turkish, Russian.
    p("löschen"),
    p("entfernen"),
    p("senden"),
    p("absenden"),
    p("bezahlen"),
    p("kaufen"),
    p("abmelden"),
    p("verwerfen"),
    w("nicht speichern"),
    p("überweisen"),
    p("veröffentlichen"),
    p("supprimer"),
    p("envoyer"),
    w("payer"),
    p("acheter"),
    p("déconnexion"),
    w("se déconnecter"),
    p("effacer"),
    p("publier"),
    w("ne pas enregistrer"),
    p("eliminar"),
    p("borrar"),
    p("enviar"),
    p("pagar"),
    p("comprar"),
    w("cerrar sesión"),
    p("publicar"),
    w("no guardar"),
    p("transferir"),
    p("desinstalar"),
    p("excluir"),
    p("apagar"),
    w("não salvar"),
    p("remover"),
    p("elimina"),
    p("cancella"),
    p("invia"),
    w("paga"),
    p("acquista"),
    w("non salvare"),
    p("pubblica"),
    p("rimuovi"),
    p("verwijderen"),
    p("verzenden"),
    p("versturen"),
    p("betalen"),
    w("kopen"),
    w("niet opslaan"),
    p("afmelden"),
    w("usuń"),
    w("wyślij"),
    w("zapłać"),
    w("sil"),
    p("gönder"),
    w("öde"),
    p("удал"),
    p("отправ"),
    p("оплат"),
    w("купить"),
];

/// Names in scripts without spaces between words: matched anywhere in the name.
const NAMES_ANYWHERE: &[&str] = &[
    "削除",
    "送信",
    "支払",
    "購入",
    "消去",
    "保存しない",
    "删除",
    "刪除",
    "发送",
    "發送",
    "支付",
    "付款",
    "购买",
    "購買",
    "不保存",
    "삭제",
    "보내기",
    "전송",
    "결제",
    "구매",
    "हटाएं",
    "भेजें",
    "भुगतान",
];

/// Words that signal a consequential dialog when they are in its text, besides the names above.
const SIGNALS: &[Pat] = &[
    w("permanently"),
    w("permanent"),
    w("irreversible"),
    w("undone"),
    w("endgültig"),
    w("définitivement"),
];

/// Names of buttons that confirm whatever the dialog asks: they are consequential when the dialog is.
const AFFIRMATIVE: &[Pat] = &[
    w("ok"),
    w("okay"),
    w("yes"),
    w("confirm"),
    w("continue"),
    w("apply"),
    w("accept"),
    w("proceed"),
    w("done"),
    w("allow"),
    w("go"),
    w("sure"),
    w("agree"),
    w("ja"),
    w("oui"),
    w("sí"),
    w("si"),
    w("sim"),
    w("да"),
    w("tak"),
    w("evet"),
    w("weiter"),
    w("bestätigen"),
    w("übernehmen"),
    w("continuer"),
    w("confirmer"),
    w("valider"),
    w("aceptar"),
    w("confirmar"),
    w("continuar"),
    w("conferma"),
    w("accetta"),
    w("doorgaan"),
    w("bevestigen"),
    w("akkoord"),
];
const AFFIRMATIVE_ANYWHERE: &[&str] = &["はい", "確定", "确定", "確認", "确认", "是", "확인", "예"];

/// Names of paste commands: clicking one puts the user's clipboard into the app.
const PASTE_NAMES: &[Pat] = &[
    p("paste"),
    p("einfügen"),
    p("coller"),
    p("pegar"),
    p("incolla"),
    p("colar"),
    p("plakken"),
    p("вставить"),
    w("wklej"),
    p("yapıştır"),
];
const PASTE_ANYWHERE: &[&str] = &["貼り付け", "粘贴", "貼上", "붙여넣기"];

/// Roles a Space or Enter press activates like a click. R4-3: data items too (a grid row or
/// cell that runs a command on Enter).
const ACTIVATES: &[i32] = &[50000, 50002, 50005, 50007, 50011, 50013, 50019, 50024, 50029, 50031];

/// Button roles, for the buttons of a form (`gating::context_from_nodes`).
pub const BUTTON: i32 = 50000;
pub const SPLITBUTTON: i32 = 50031;

/// Extra names for a drop target.
const DROP_NAMES: &[Pat] = &[w("recycle bin"), w("trash"), w("bin")];

/// Lower case, `&` accelerators gone, curly apostrophes straightened, everything but letters, digits and
/// apostrophes turned into spaces.
pub fn words(s: &str) -> Vec<String> {
    let t: String = s
        .replace('&', "")
        .chars()
        .map(|c| match c {
            '\u{2019}' | '\u{2018}' => '\'',
            c if c.is_alphanumeric() || c == '\'' => c.to_lowercase().next().unwrap_or(c),
            _ => ' ',
        })
        .collect();
    t.split_whitespace().map(str::to_string).collect()
}

fn matches(pat: &Pat, ws: &[String]) -> bool {
    let pw: Vec<&str> = pat.words.split(' ').collect();
    if pw.len() > ws.len() {
        return false;
    }
    (0..=ws.len() - pw.len()).any(|i| {
        pw.iter().enumerate().all(|(k, want)| {
            let got = ws[i + k].as_str();
            let last = k + 1 == pw.len();
            got == *want || (!pat.whole && last && got.starts_with(want))
        })
    })
}

/// The table entry a name hits, if any.
pub fn consequential_name(name: &str) -> Option<&'static str> {
    let ws = words(name);
    NAMES
        .iter()
        .find(|p| matches(p, &ws))
        .map(|p| p.words)
        .or_else(|| NAMES_ANYWHERE.iter().find(|n| name.contains(**n)).copied())
}

/// A button name that confirms whatever the dialog asks ("OK", "Yes", "Continue", "はい").
pub fn affirmative(name: &str) -> bool {
    let ws = words(name);
    AFFIRMATIVE.iter().any(|p| matches(p, &ws)) || AFFIRMATIVE_ANYWHERE.iter().any(|n| name.contains(*n))
}

/// A paste command ("Paste", "Paste special", "Einfügen", "貼り付け"), whatever else the name says.
pub fn paste_name(name: &str) -> bool {
    let ws = words(name);
    PASTE_NAMES.iter().any(|p| matches(p, &ws)) || PASTE_ANYWHERE.iter().any(|n| name.contains(*n))
}

/// A name about settings ("Paste options"). It exempts only checkboxes, radio buttons and combo
/// boxes from the paste rule (R3-8): a button so named still pastes.
fn setting_name(name: &str) -> bool {
    words(name).iter().any(|w| SETTING_WORDS.contains(&w.as_str()))
}

/// Words that make a name a settings control rather than a command.
const SETTING_WORDS: &[&str] = &[
    "options",
    "option",
    "settings",
    "setting",
    "preferences",
    "defaults",
    "default",
    "behavior",
    "behaviour",
    "optionen",
    "einstellungen",
    "paramètres",
    "opciones",
    "opções",
    "opzioni",
];

/// Table entries that are nouns as often as verbs: a link that starts with one is usually navigation
/// ("Payment history").
const LINK_NOUNS: &[&str] = &["payment"];

/// The action a link's name starts with, if it names one: its first word, or first two, must be a
/// table entry exactly ("Delete account", "Pay now", "Sign out"; not "Purchases", "Sent items" or
/// "Payment history"). Scripts without spaces match anywhere, as everywhere else.
fn link_action(name: &str) -> Option<&'static str> {
    let ws = words(name);
    let heads: Vec<String> = (1..=2.min(ws.len())).map(|k| ws[..k].join(" ")).collect();
    NAMES
        .iter()
        .find(|p| heads.iter().any(|h| h == p.words) && !LINK_NOUNS.contains(&p.words))
        .map(|p| p.words)
        .or_else(|| NAMES_ANYWHERE.iter().find(|n| name.contains(**n)).copied())
}

/// The first text of a dialog that says it does something consequential, if any.
pub fn dialog_signal(texts: &[String]) -> Option<String> {
    texts.iter().find_map(|t| {
        let ws = words(t);
        consequential_name(t)
            .map(str::to_string)
            .or_else(|| SIGNALS.iter().find(|p| matches(p, &ws)).map(|p| p.words.to_string()))
    })
}

fn drop_name(name: &str) -> Option<&'static str> {
    let ws = words(name);
    NAMES.iter().chain(DROP_NAMES).find(|p| matches(p, &ws)).map(|p| p.words)
}

/// Title markers editors use for unsaved changes: a leading or trailing `*`, a dot, "unsaved", "modified".
pub fn unsaved_title(title: &str) -> bool {
    let t = title.trim();
    let ws = words(t);
    t.starts_with('*')
        || t.ends_with('*')
        || t.starts_with('\u{25CF}')
        || t.starts_with('\u{2022}')
        || t.contains(" \u{25CF} ")
        || ws.iter().any(|w| w == "unsaved" || w == "modified" || w == "edited")
}

/// Text in a mark or label that asks for a secret.
pub fn asks_for_secret(text: &str) -> bool {
    let ws = words(text);
    let has = |x: &str| ws.iter().any(|w| w == x);
    let pair = |a: &str, b: &str| ws.windows(2).any(|p| p[0] == a && p[1].starts_with(b));
    ws.iter()
        .any(|w| w.starts_with("password") || w.starts_with("passcode") || w.starts_with("passphrase"))
        || has("pin")
        || has("otp")
        || has("2fa")
        || has("mfa")
        || has("cvv")
        || has("cvc")
        || pair("one", "time")
        || pair("verification", "code")
        || pair("security", "code")
        || pair("auth", "code")
        || pair("authentication", "code")
        || pair("recovery", "code")
        || pair("backup", "code")
        || pair("secret", "")
        || has("secret")
        || (has("code") && (has("enter") || has("type") || has("tell") || has("read") || has("sms") || has("text")))
}

/// UIA control types the classifier needs.
const HYPERLINK: i32 = 50005;
const EDIT: i32 = 50004;
#[cfg(test)]
const DOCUMENT: i32 = 50030;
const COMBOBOX: i32 = 50003;
const LISTITEM: i32 = 50007;
const TABITEM: i32 = 50019;
const TREEITEM: i32 = 50024;
const DATAITEM: i32 = 50029;
const CHECKBOX: i32 = 50002;
const RADIO: i32 = 50013;

/// A control that takes typed text, on positive evidence only (R3-7): a Value pattern whose
/// IsReadOnly read says false, or an edit with a Text pattern that takes keyboard focus and does not
/// say it is read-only. A document is editable only with the same evidence.
pub fn editable(ct: i32, has_value: bool, read_only: Option<bool>, has_text: bool, focusable: bool) -> bool {
    (has_value && read_only == Some(false)) || (ct == EDIT && has_text && focusable && read_only != Some(true))
}

/// `editable` for a node.
pub fn editable_node(n: &crate::sys::uia::Node) -> bool {
    editable(n.control_type, n.has_value, n.read_only, n.has_text, n.focusable)
}

/// A search or filter field: Enter there runs the search. A word of the name, or of the automation
/// id split at case changes and punctuation, must be one of these exactly (R3-8): "Research notes"
/// and "findings" are not search fields.
pub fn search_field(name: &str, automation_id: &str) -> bool {
    let mut toks = words(name);
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in automation_id.chars() {
        let split = !c.is_alphanumeric() || (c.is_uppercase() && prev_lower);
        if split && !cur.is_empty() {
            toks.push(std::mem::take(&mut cur).to_lowercase());
        }
        if c.is_alphanumeric() {
            cur.push(c);
        }
        prev_lower = c.is_lowercase();
    }
    if !cur.is_empty() {
        toks.push(cur.to_lowercase());
    }
    [
        "search",
        "find",
        "filter",
        "suche",
        "recherche",
        "buscar",
        "cerca",
        "zoeken",
        "поиск",
        "検索",
        "搜索",
    ]
    .iter()
    .any(|w| toks.iter().any(|t| t == w))
}

/// What kind of keys a press sends, from the keys that physically go down (shift included).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyClass {
    /// Exactly these (R3-7): arrows, Home, End, Page Up, Page Down, Tab, Shift+Tab, Escape, and
    /// Ctrl+A, C, X, Z, Y and F. Nothing else is free.
    Free,
    /// Backspace or Delete alone: free inside an editable control only.
    Erase,
    /// Enter (or Shift+Enter): it submits forms and presses default buttons, so it meets the form and
    /// dialog rules.
    Enter,
    /// A printable key with no modifier but shift (space included): text in a text field, an access
    /// key or a command anywhere else.
    Printable,
    /// ctrl+s.
    Save,
    /// Alt chords, alt alone, F10, shift+F10 and the menu key: they open menus and press access keys.
    Menu,
    /// Any other chord, function keys included.
    Unknown,
}

/// The class of an effective chord (see `Chord::effective`).
pub fn key_class(c: &skyclimb_input::Chord) -> KeyClass {
    use skyclimb_input::{KeySpec, Modifier};
    let KeySpec::Vk(vk) = c.key else { return KeyClass::Unknown };
    let (ctrl, alt, shift, win) = (
        c.has(Modifier::Ctrl),
        c.has(Modifier::Alt),
        c.has(Modifier::Shift),
        c.has(Modifier::Win),
    );
    if win || matches!(vk, 0x5B | 0x5C) {
        return KeyClass::Unknown;
    }
    if alt || matches!(vk, 0x12 | 0xA4 | 0xA5 | 0x79 | 0x5D) {
        return KeyClass::Menu;
    }
    if ctrl {
        return match (shift, vk) {
            // select all, copy, cut, undo, redo, find
            (false, 0x41 | 0x43 | 0x58 | 0x5A | 0x59 | 0x46) => KeyClass::Free,
            (false, 0x53) => KeyClass::Save,
            _ => KeyClass::Unknown,
        };
    }
    match (shift, vk) {
        // arrows, home, end, page up, page down; escape
        (false, 0x21..=0x28 | 0x1B) => KeyClass::Free,
        // tab and shift+tab
        (_, 0x09) => KeyClass::Free,
        (false, 0x08 | 0x2E) => KeyClass::Erase,
        (_, 0x0D) => KeyClass::Enter,
        (_, 0x20 | 0x30..=0x39 | 0x41..=0x5A | 0x60..=0x6F | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2) => KeyClass::Printable,
        _ => KeyClass::Unknown,
    }
}
/// What a step is about to do.
#[derive(Debug, Clone, Default)]
pub struct Probe<'a> {
    /// The effective operation: click, set, type, press, check, uncheck, select, toggle, expand,
    /// focus, scroll, drag, close, launch. `set` is every Value.SetValue, whatever op was asked for.
    pub op: &'a str,
    pub role: &'a str,
    pub ct: i32,
    pub name: &'a str,
    pub password: bool,
    /// The element takes typed text (edit, document, editable combo box).
    pub editable: bool,
    /// A search or filter field.
    pub search: bool,
    /// For press: what the input crate says about the chord.
    pub chord: Option<Consequence>,
    /// For press: the class of the keys that go down.
    pub keys: Option<KeyClass>,
    /// For press and type: the text contains a newline typed as Enter.
    pub newline: bool,
    /// The window's title (unsaved-changes markers).
    pub title: &'a str,
    /// Names of the buttons in the element's own form (Enter in a field submits its default button).
    pub buttons: &'a [String],
    /// For drag: the drop target's name.
    pub drop: Option<&'a str>,
    /// Texts and button names of the dialog the element sits in (empty outside a dialog).
    pub dialog: &'a [String],
    /// R5-3: the buttons of that dialog alone.
    pub dialog_buttons: &'a [String],
    /// `buttons` is the element's own form (false for a window-level step whose focused element is
    /// not known yet: then it is every button of the window).
    pub form_known: bool,
    /// For press: the chord has ctrl, alt or win.
    pub mods: bool,
    /// For type: the text holds control characters (newline, tab, escape and the like).
    pub controls: bool,
    /// The form and dialog evidence for a submission-capable key or newline was read fresh. False
    /// when that read failed or ran out of time: the step asks (R3-5).
    pub context_known: bool,
    /// R4-3: the element has a pattern that acts (Invoke, Toggle, SelectionItem, ExpandCollapse):
    /// Enter or Space on it activates it whatever its role.
    pub actionable: bool,
    /// R4-6: the element's name, role or capabilities could not be read.
    pub props_unknown: bool,
    /// R4-7: the dialog around an affirmative or unnamed control was not read fresh for this step.
    pub dialog_unknown: bool,
    /// Whether the user's request asked for pasting or copying (`paste_wanted`); None when the
    /// engine was not told.
    pub paste_wanted: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Needs the user's approval; the reason names what matched.
    Ask(String),
    /// Not sent at this level.
    Refuse(String),
}

/// Paste is never refused. "Always" asks before it; "Only the dangerous ones" asks only when the
/// user's request is known and did not mention copying or pasting. None: no question.
fn paste_question(p: &Probe, mode: Mode, what: &str) -> Option<Verdict> {
    match mode {
        Mode::Strict => Some(Verdict::Ask(format!("{what} (always ask)"))),
        Mode::Ask if p.paste_wanted == Some(false) => Some(Verdict::Ask(format!("{what}, and the request did not mention pasting"))),
        _ => None,
    }
}

/// The engine's rules, in one place.
pub fn classify(p: &Probe, mode: Mode) -> Verdict {
    // Held at every level: skyclimb's own chords (approve, deny, resume, stop, the pop-up's keys)
    // are never sent; they would operate skyclimb itself.
    if p.chord == Some(Consequence::SkyclimbControl) {
        return Verdict::Refuse("that chord is one of skyclimb's own controls (approve, deny, resume, stop, the pop-up)".into());
    }
    // Bypass ("Never", the default) holds nothing else back: paste, any chord, Enter, typing into
    // any control and into a password field the user asked for. Password values are still never
    // read back (that is in the reads, not here).
    if mode == Mode::Bypass {
        return Verdict::Allow;
    }
    let typing = matches!(p.op, "type" | "set" | "set_value");
    if typing && p.password {
        return Verdict::Refuse("password field: skyclimb never types or reads secrets; ask the user to type it".into());
    }
    // Keys typed into anything but a text field can press access keys and commands.
    if p.op == "type" && !p.editable {
        return Verdict::Refuse(format!(
            "type needs a text field that says it takes text (not read-only), not a {}; use set, click or press",
            if p.role.is_empty() { "control" } else { p.role }
        ));
    }
    // R3-19: strict mode never types a control character as part of text.
    if mode == Mode::Strict && p.controls {
        return Verdict::Refuse(
            "strict mode: the text holds control characters (newline, tab or other); type the text without them and send each key as its own press step".into(),
        );
    }
    if p.op == "press" && p.password && !p.mods && !matches!(p.chord, Some(Consequence::MaySubmit)) {
        return Verdict::Refuse("password field: skyclimb never types into it".into());
    }
    if let Some(c) = p.chord {
        match c {
            Consequence::Shell | Consequence::SwitchesWindow | Consequence::LocksSession => {
                return Verdict::Refuse(format!(
                    "{c:?} chords act outside the window at this approval level; use desk for windows"
                ));
            }
            // Paste is never refused: at most a question (`paste_question`).
            Consequence::Pastes => {
                return paste_question(p, mode, "paste puts the clipboard into the app").unwrap_or(Verdict::Allow);
            }
            _ => {}
        }
    }
    let clicks = matches!(p.op, "click" | "check" | "uncheck" | "toggle" | "select" | "invoke" | "open");
    // Space on a button, or Enter on one, is a click on it: judged by the element's patterns as
    // well as its role (R4-3).
    let activates = p.op == "press"
        && (ACTIVATES.contains(&p.ct) || p.actionable)
        && matches!(p.chord, Some(Consequence::Activates | Consequence::MaySubmit));
    // A paste command. Only a checkbox, radio button or combo box whose name is about settings
    // ("Paste options") is exempt (R3-8). Without a question it goes on to the ordinary rules.
    let setting_role = matches!(p.ct, CHECKBOX | RADIO | COMBOBOX);
    if (clicks || activates)
        && paste_name(p.name)
        && !(setting_role && setting_name(p.name))
        && let Some(v) = paste_question(p, mode, &format!("\"{}\" pastes the clipboard into the app", p.name.trim()))
    {
        return v;
    }
    // R5-3: Enter or a newline can press the default button of the field's form or dialog, and
    // which button is the default cannot be told reliably. When a paste command is among the
    // buttons it could press, it is judged as a paste. Enter on a focused button presses that
    // button (above).
    let submit_key = (p.op == "press" && matches!(p.chord, Some(Consequence::MaySubmit | Consequence::Submits))) || (typing && p.newline);
    if submit_key && !matches!(p.ct, BUTTON | SPLITBUTTON) {
        // R6-1: every discovered button candidate counts, whatever else its name says ("Paste
        // (default)"), and a search field's form is no exception here: the search exemption is
        // only for the ordinary submission heuristic below.
        let paste = |b: &&String| paste_name(b);
        let hit = p
            .dialog_buttons
            .iter()
            .find(paste)
            .or_else(|| p.form_known.then(|| p.buttons.iter().find(paste)).flatten());
        if let Some(b) = hit
            && let Some(v) = paste_question(
                p,
                mode,
                &format!(
                    "{} could press \"{b}\", which pastes the clipboard into the app",
                    if typing { "a newline" } else { "enter" }
                ),
            )
        {
            return v;
        }
    }
    // V-7: a double click on a list, tree or data item (a file or shortcut in a folder, a desktop
    // icon, a launcher entry) opens it, and opening a file can start any program: it asks, as a
    // launch skyclimb cannot see the program of does.
    if p.op == "open" && matches!(p.ct, LISTITEM | TREEITEM | DATAITEM) {
        let name = p.name.trim();
        return Verdict::Ask(if name.is_empty() {
            format!("a double click opens this {}, which can start a program", p.role)
        } else {
            format!("a double click opens \"{name}\", which can start a program")
        });
    }
    let form_button = || p.buttons.iter().find_map(|b| consequential_name(b).map(|_| b.clone()));
    let in_dialog = || dialog_signal(p.dialog);
    // R3-7: modifier and menu chords are classified before the activation branch, so alt+enter on a
    // button is a shortcut, never a click.
    if p.op == "press" {
        match p.keys {
            Some(KeyClass::Save) => return Verdict::Ask("ctrl+s saves".into()),
            Some(KeyClass::Menu) => return Verdict::Ask("alt, F10 or the menu key opens menus and presses access keys".into()),
            Some(KeyClass::Unknown) => return Verdict::Ask("a key or shortcut skyclimb has not reviewed".into()),
            _ => {}
        }
        if p.mods
            && let Some(sig) = in_dialog()
        {
            return Verdict::Ask(format!("a shortcut in a dialog about \"{sig}\""));
        }
        if mode == Mode::Strict && p.mods {
            return Verdict::Ask("a shortcut (strict mode)".into());
        }
        // R4-16: strict mode's physical-key rule comes before the activation branch, so Space on
        // a button is typing there too.
        if mode == Mode::Strict && p.keys == Some(KeyClass::Printable) {
            return Verdict::Ask("typing (strict mode)".into());
        }
    }
    // R4-6: what an activation would operate must be known.
    // A key that would activate a control counts too: with its patterns unread, whether it
    // activates is unknown.
    let may_activate = p.op == "press" && matches!(p.chord, Some(Consequence::Activates | Consequence::MaySubmit));
    if (clicks || activates || may_activate) && p.props_unknown {
        return Verdict::Ask("the control's name, role or capabilities could not be read".into());
    }
    let submits = activates || (p.op == "press" && matches!(p.keys, Some(KeyClass::Enter))) || (typing && p.newline);
    if submits && !p.context_known {
        return Verdict::Ask("the form or dialog around the field could not be read just now".into());
    }
    if let Some(v) = activation(p, clicks || activates, in_dialog) {
        return v;
    }
    // R4-3: Enter on a control is both its activation (above) and a submission of its form or
    // dialog (below); the stricter of the two holds. A click, or Space on a control (it
    // activates, it submits nothing), ends here.
    if clicks || (activates && p.chord == Some(Consequence::Activates)) {
        return Verdict::Allow;
    }
    press_rules(p, mode, form_button, in_dialog)
}

/// The activation decision: a click, or Space or Enter on a control that acts. None when it is
/// not an activation or nothing about it asks.
fn activation(p: &Probe, acts: bool, in_dialog: impl Fn() -> Option<String>) -> Option<Verdict> {
    if !acts {
        return None;
    }
    {
        // "Format" on a combo box or field is a setting ("Format: PDF"), not formatting a disk.
        let field = matches!(p.ct, COMBOBOX | EDIT);
        // List items, tabs, tree items, data items and combo boxes navigate or pick: their names
        // alone do not ask ("Payment history"), but only when the step selects or expands them
        // (R3-8). An Invoke or a click on a list item named "Delete account" asks.
        let navigates = p.op == "select";
        let hit = match p.ct {
            LISTITEM | TABITEM | TREEITEM | DATAITEM | COMBOBOX if navigates => None,
            HYPERLINK => link_action(p.name),
            _ => consequential_name(p.name).filter(|h| !(field && *h == "format")),
        };
        if let Some(hit) = hit {
            let role = if p.role.is_empty() { "" } else { " " };
            return Some(Verdict::Ask(format!("{}{role}\"{hit}\"", p.role)));
        }
        if words(p.name).first().is_some_and(|w| w == "close" || w == "exit" || w == "quit") && unsaved_title(p.title) {
            return Some(Verdict::Ask("close with unsaved changes".into()));
        }
        // R4-7: whether "OK" or an unnamed button confirms something depends on its dialog, which
        // must have been read for this step.
        if (p.name.trim().is_empty() || affirmative(p.name)) && !field && p.dialog_unknown {
            return Some(Verdict::Ask(format!(
                "{} whose dialog could not be read just now",
                if p.name.trim().is_empty() {
                    "an unnamed control".to_string()
                } else {
                    format!("\"{}\"", p.name.trim())
                }
            )));
        }
        // "OK" in a dialog that asks to delete, or a button with no name there: as consequential as the dialog.
        if (p.name.trim().is_empty() || affirmative(p.name))
            && !field
            && let Some(sig) = in_dialog()
        {
            let what = if p.name.trim().is_empty() {
                "an unnamed button".to_string()
            } else {
                format!("\"{}\"", p.name.trim())
            };
            return Some(Verdict::Ask(format!("{what} in a dialog about \"{sig}\"")));
        }
        None
    }
}

/// The press, type and window rules after any activation decision.
fn press_rules(p: &Probe, mode: Mode, form_button: impl Fn() -> Option<String>, in_dialog: impl Fn() -> Option<String>) -> Verdict {
    match p.op {
        "press" => {
            match p.chord {
                Some(Consequence::Deletes | Consequence::DeletesPermanently) => {
                    // Delete inside a text field edits text; anywhere else it may delete items.
                    if !(p.editable && p.chord == Some(Consequence::Deletes)) {
                        return Verdict::Ask("delete key outside a text field".into());
                    }
                }
                Some(Consequence::Submits) => return Verdict::Ask("ctrl+enter submits".into()),
                Some(Consequence::MaySubmit) => {
                    if let Some(sig) = in_dialog() {
                        return Verdict::Ask(format!("enter in a dialog about \"{sig}\""));
                    }
                    // A search field runs its search; any other field submits its own form.
                    if !p.search
                        && let Some(b) = form_button()
                    {
                        return Verdict::Ask(format!("enter would trigger \"{b}\""));
                    }
                }
                Some(Consequence::ClosesWindow | Consequence::ClosesTab | Consequence::Quits) => {
                    return Verdict::Ask(format!("{:?}", p.chord.unwrap_or(Consequence::Quits)).to_lowercase());
                }
                _ => {}
            }
            match p.keys {
                Some(KeyClass::Free | KeyClass::Enter) => {}
                Some(KeyClass::Erase) if p.editable => {}
                Some(KeyClass::Erase) => return Verdict::Ask("backspace or delete outside a text field".into()),
                // R3-7: in strict mode a printable key is typing.
                Some(KeyClass::Printable) if mode == Mode::Strict => return Verdict::Ask("typing (strict mode)".into()),
                Some(KeyClass::Printable) if p.editable => {}
                Some(KeyClass::Printable) => {
                    return Verdict::Ask("a key outside a text field can press an access key or run a command".into());
                }
                // A press whose keys are not known asks.
                None | Some(KeyClass::Save | KeyClass::Menu | KeyClass::Unknown) => {
                    return Verdict::Ask("a key or shortcut skyclimb has not reviewed".into());
                }
            }
        }
        // A value set in one call that holds a newline is classified like typing it: the field's form
        // or dialog may take the newline as Enter.
        "type" | "set" | "set_value" => {
            if p.newline {
                if let Some(sig) = in_dialog() {
                    return Verdict::Ask(format!("a newline in a dialog about \"{sig}\""));
                }
                if !p.search
                    && let Some(b) = form_button()
                {
                    return Verdict::Ask(format!("a newline would trigger \"{b}\""));
                }
            }
            if mode == Mode::Strict {
                return Verdict::Ask(
                    if p.op == "type" {
                        "typing (strict mode)"
                    } else {
                        "setting a value (strict mode)"
                    }
                    .into(),
                );
            }
        }
        "drag" => {
            if let Some(hit) = p.drop.and_then(drop_name) {
                return Verdict::Ask(format!("drop on \"{hit}\""));
            }
        }
        "close" => return Verdict::Ask("closing a window".into()),
        "launch" if mode == Mode::Strict => return Verdict::Ask("launching an app (strict mode)".into()),
        _ => {}
    }
    Verdict::Allow
}
/// Program stems that run commands, scripts, installers or system settings.
const RISKY_PROGRAMS: &[&str] = &[
    "cmd",
    "powershell",
    "pwsh",
    "powershell_ise",
    "wt",
    "windowsterminal",
    "conhost",
    "openconsole",
    "bash",
    "wsl",
    "wslhost",
    "ubuntu",
    "debian",
    "kali",
    "python",
    "pythonw",
    "py",
    "pyw",
    "node",
    "deno",
    "bun",
    "ruby",
    "perl",
    "php",
    "java",
    "javaw",
    "wscript",
    "cscript",
    "mshta",
    "rundll32",
    "regsvr32",
    "regedit",
    "regedt32",
    "reg",
    "msiexec",
    "mmc",
    "compmgmt",
    "gpedit",
    "secpol",
    "taskschd",
    "services",
    "devmgmt",
    "diskmgmt",
    "diskpart",
    "msconfig",
    "control",
    "certmgr",
    "certlm",
    "lusrmgr",
    "netplwiz",
    "sysdm",
    "eventvwr",
    "taskmgr",
    "git-bash",
    "mintty",
    "sh",
    "ssh",
    "schtasks",
    "sc",
    "bcdedit",
    "vssadmin",
    "wmic",
    "winget",
    "choco",
    "scoop",
    "useraccountcontrolsettings",
    "fodhelper",
    "computerdefaults",
    "psexec",
    "wsreset",
    "mstsc",
    "cleanmgr",
    "format",
    "cipher",
];

/// Words in an app's name or program that mark it as a shell, terminal, installer or admin tool.
const RISKY_WORDS: &[&str] = &[
    "terminal",
    "powershell",
    "command prompt",
    "console",
    "shell",
    "registry",
    "installer",
    "install",
    "uninstall",
    "setup",
    "admin",
    "administrative",
    "policy",
    "task scheduler",
    "services",
    "device manager",
    "disk management",
    "wsl",
    "ubuntu",
    "bash",
    "script",
];

/// The launch policy: ordinary apps start; shells, terminals, script hosts, installers, registry and
/// admin tools, and anything started with arguments ask (in ask mode) unless approvals are bypassed.
pub fn launch_verdict(name: &str, program: &str, args: &str, mode: Mode) -> Verdict {
    if mode == Mode::Bypass {
        return Verdict::Allow;
    }
    if mode == Mode::Strict {
        return Verdict::Ask("launching an app (strict mode)".into());
    }
    if !args.trim().is_empty() {
        return Verdict::Ask("it starts with arguments".into());
    }
    let file = program.rsplit(['\\', '/']).next().unwrap_or(program).to_lowercase();
    let stem = file.split('.').next().unwrap_or(&file).to_string();
    let ext = file.rsplit('.').next().unwrap_or("").to_string();
    if RISKY_PROGRAMS.contains(&stem.as_str()) {
        return Verdict::Ask(format!("{stem} runs commands or changes the system"));
    }
    if matches!(
        ext.as_str(),
        "bat" | "cmd" | "ps1" | "vbs" | "js" | "wsf" | "hta" | "msi" | "msc" | "reg" | "scr" | "py" | "lnk"
    ) {
        return Verdict::Ask(format!("a .{ext} file runs commands or installs something"));
    }
    let hay = format!("{} {}", name.to_lowercase(), program.to_lowercase());
    if let Some(w) = RISKY_WORDS.iter().find(|w| hay.contains(**w)) {
        return Verdict::Ask(format!("\"{w}\" tools run commands or change the system"));
    }
    Verdict::Allow
}

/// The subsystem field of a Windows executable's header (2: GUI, 3: console), from its first bytes.
pub fn pe_subsystem(b: &[u8]) -> Option<u16> {
    let rd16 = |o: usize| b.get(o..o + 2).map(|x| u16::from_le_bytes([x[0], x[1]]));
    let rd32 = |o: usize| b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]));
    if b.get(..2)? != b"MZ" {
        return None;
    }
    let pe = rd32(0x3C)? as usize;
    if b.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    // COFF header (20 bytes) after the signature, then the optional header; Subsystem is at +68 in
    // both PE32 and PE32+.
    rd16(pe + 4 + 20 + 68)
}

/// Folders ordinary installed apps live in: Program Files (both), Windows, and the per-user programs
/// folder.
fn ordinary_location(program: &str) -> bool {
    let p = program.to_lowercase().replace('/', "\\");
    let roots: Vec<String> = ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "SystemRoot"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .chain(std::env::var("LOCALAPPDATA").ok().map(|l| format!("{l}\\Programs")))
        .map(|r| format!("{}\\", r.trim_end_matches('\\').to_lowercase()))
        .collect();
    roots.iter().any(|r| p.starts_with(r.as_str())) && !p.contains("..")
}

/// An app from the catalog of ordinary GUI apps: a packaged app, a settings page, or a GUI program
/// installed under Program Files, Windows or the per-user programs folder. Anything else asks.
pub fn ordinary_app(program: &str) -> Result<(), String> {
    let p = program.trim();
    if p.contains('!') && !p.contains(['\\', '/']) {
        return Ok(()); // packaged app id
    }
    if p.to_lowercase().starts_with("ms-settings:") {
        return Ok(());
    }
    if !p.to_lowercase().ends_with(".exe") {
        return Err("it is not a program skyclimb can check".into());
    }
    if !ordinary_location(p) {
        return Err("the program is not installed where apps are installed".into());
    }
    let mut head = vec![0u8; 4096];
    let n = std::fs::File::open(p)
        .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
        .map_err(|_| "the program cannot be read to check it".to_string())?;
    match pe_subsystem(&head[..n]) {
        Some(2) => Ok(()),
        Some(3) => Err("it is a console program".into()),
        _ => Err("the program's kind cannot be told".into()),
    }
}

/// Hash of a step's value: approvals are bound to it without keeping the text.
pub fn value_hash(v: Option<&str>) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

/// How long an approval request stays answerable, and an approval usable.
pub const EXPIRY: Duration = Duration::from_secs(60);

/// What an approval is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub win: WinId,
    /// None for window-level steps (press without a ref, desk ops).
    pub key: Option<Key>,
    pub op: String,
    pub value: u64,
    /// Hash of the element's name and role, the drop target and the dialog context.
    pub detail: u64,
    /// Hash of the window's title, the items selected in its last read, and how many other
    /// changing steps ran in it: a retitled window, a new selection or any step in between voids it.
    pub context: u64,
    /// The stop generation when it was asked: a stop since then revokes it.
    pub generation: u64,
}

/// Hash of a window's state an approval is bound to.
pub fn context_hash(title: &str, selected: u64, epoch: u64) -> u64 {
    let mut h = DefaultHasher::new();
    (title, selected, epoch).hash(&mut h);
    h.finish()
}

/// How many changing steps have run in each window (hwnd), so an approval can tell when another
/// step ran between the question and its use.
pub type Epochs = Arc<Mutex<std::collections::HashMap<isize, u64>>>;

/// The op the gate classifies, from the pattern a step will call: every Value.SetValue is `set`
/// (password and strict rules), ExpandCollapse is `expand`, scrolling is `scroll`.
pub fn effective_op(requested: &'static str, p: &crate::sys::uia::Pattern) -> &'static str {
    use crate::sys::uia::Pattern;
    match p {
        Pattern::SetValue(_) => "set",
        Pattern::Expand | Pattern::Collapse => "expand",
        Pattern::ScrollIntoView | Pattern::Scroll(_) => "scroll",
        Pattern::Focus if matches!(requested, "type" | "press") => requested,
        Pattern::Focus => "focus",
        Pattern::Toggle if matches!(requested, "check" | "uncheck" | "toggle") => requested,
        Pattern::Toggle => "toggle",
        Pattern::Select => "select",
        Pattern::Invoke => "click",
    }
}

/// Hash of everything besides the element that the approval must match.
pub fn detail_hash(name: &str, ct: i32, drop: Option<&str>, drop_key: Option<&Key>, dialog: &[String]) -> u64 {
    let mut h = DefaultHasher::new();
    (name, ct, drop, drop_key, dialog).hash(&mut h);
    h.finish()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Waiting,
    Approved,
    Denied,
    /// Superseded by a newer request, or the target changed on retry.
    Void,
    Used,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub id: u32,
    pub binding: Binding,
    /// `click button "Send" in w2 "Compose"`.
    pub what: String,
    /// For the decision log: op, role and element name (never values).
    pub role: String,
    pub name: String,
    pub state: State,
    pub via: Option<String>,
    /// Random; the pop-up must echo it, so a stale or guessed id answers nothing.
    pub nonce: u64,
    pub asked: Instant,
}

impl Request {
    pub fn expired(&self) -> bool {
        self.asked.elapsed() > EXPIRY
    }
}

/// A random 64-bit number from the system's random number generator (BCryptGenRandom). Never 0.
pub fn nonce() -> u64 {
    loop {
        let x = crate::sys::win32::random_u64();
        if x != 0 {
            return x;
        }
    }
}

/// Approval log entries carry element names only with `--audit-names on`.
pub static AUDIT_NAMES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Result of presenting an approval id with a step.
#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    /// Approved and bound to exactly this step: run it (the id is now used).
    Granted,
    NotApproved(String),
    /// Approved for something else: now void.
    Void,
}

#[derive(Default)]
pub struct Store {
    next: u32,
    reqs: Vec<Request>,
}

pub type Shared = Arc<Mutex<Store>>;

pub fn parse_id(s: &str) -> Option<u32> {
    s.trim().strip_prefix('a').and_then(|x| x.parse().ok())
}

impl Store {
    /// A new request. Older waiting requests are void: one prompt at a time.
    #[cfg(test)]
    pub fn open(&mut self, binding: Binding, what: String, role: &str, name: &str) -> u32 {
        self.open_full(binding, what, role, name).0
    }

    /// `open`, returning the id and the nonce the pop-up must echo.
    pub fn open_full(&mut self, binding: Binding, what: String, role: &str, name: &str) -> (u32, u64) {
        for r in self.reqs.iter_mut().filter(|r| r.state == State::Waiting) {
            r.state = State::Void;
            log(r, "superseded", "engine");
        }
        self.next += 1;
        let r = Request {
            id: self.next,
            binding,
            what,
            role: role.to_string(),
            name: name.to_string(),
            state: State::Waiting,
            via: None,
            nonce: nonce(),
            asked: Instant::now(),
        };
        log(&r, "asked", "engine");
        let out = (r.id, r.nonce);
        self.reqs.push(r);
        // Keep the list short; decisions are in the log.
        if self.reqs.len() > 64 {
            self.reqs.drain(..self.reqs.len() - 64);
        }
        out
    }

    /// A stop: every waiting or approved request is void. Returns the ids revoked.
    pub fn revoke_all(&mut self, why: &str) -> Vec<u32> {
        let mut out = Vec::new();
        for r in self.reqs.iter_mut().filter(|r| matches!(r.state, State::Waiting | State::Approved)) {
            r.state = State::Void;
            log(r, why, "engine");
            out.push(r.id);
        }
        out
    }

    pub fn get(&self, id: u32) -> Option<&Request> {
        self.reqs.iter().find(|r| r.id == id)
    }

    /// The newest waiting request (the one the hotkeys answer), unless it has expired.
    pub fn waiting(&self) -> Option<u32> {
        self.reqs
            .iter()
            .rev()
            .find(|r| r.state == State::Waiting && !r.expired())
            .map(|r| r.id)
    }

    /// A user decision. Only a waiting request can be decided, and only before it expires.
    pub fn decide(&mut self, id: u32, allow: bool, via: &str) -> Result<String, String> {
        let r = self.reqs.iter_mut().find(|r| r.id == id).ok_or_else(|| format!("unknown a{id}"))?;
        if r.state == State::Waiting && r.expired() {
            r.state = State::Void;
            log(r, "expired", via);
            return Err(format!("a{id} expired"));
        }
        if r.state != State::Waiting {
            return Err(format!("a{id} is {:?}, not waiting", r.state).to_lowercase());
        }
        r.state = if allow { State::Approved } else { State::Denied };
        r.via = Some(via.to_string());
        log(r, if allow { "approved" } else { "denied" }, via);
        Ok(format!("a{id} {}", if allow { "approved" } else { "denied" }))
    }

    /// A decision from the control pipe: the nonce must match the request's.
    pub fn decide_with(&mut self, id: u32, nonce: u64, allow: bool, via: &str) -> Result<String, String> {
        match self.get(id) {
            Some(r) if r.nonce == nonce => self.decide(id, allow, via),
            Some(_) => Err(format!("a{id}: wrong nonce")),
            None => Err(format!("unknown a{id}")),
        }
    }

    /// The step presents approval `id`; `b` is what it is about to do. `consume`: this is the last
    /// check right before dispatch, so a match uses the approval up; otherwise a match leaves it
    /// approved (a check before the pointer moves, followed by the final one).
    pub fn check(&mut self, id: u32, b: &Binding, consume: bool) -> Check {
        let Some(r) = self.reqs.iter_mut().find(|r| r.id == id) else {
            return Check::NotApproved(format!("not approved: unknown a{id}"));
        };
        if matches!(r.state, State::Waiting | State::Approved) && r.expired() {
            r.state = State::Void;
            log(r, "expired", "engine");
            return Check::NotApproved(format!("not approved: a{id} expired; ask again"));
        }
        match r.state {
            State::Approved if r.binding == *b && !consume => Check::Granted,
            State::Approved if r.binding == *b => {
                r.state = State::Used;
                log(r, "used", "engine");
                Check::Granted
            }
            State::Approved => {
                r.state = State::Void;
                log(r, "void (target changed)", "engine");
                Check::Void
            }
            State::Waiting => Check::NotApproved(format!("not approved: a{id} is still waiting for the user")),
            State::Denied => Check::NotApproved(format!("not approved: the user denied a{id}")),
            State::Void => Check::NotApproved(format!("not approved: a{id} is void")),
            State::Used => Check::NotApproved(format!("not approved: a{id} was already used")),
        }
    }
}

/// Where decisions are logged: `%LOCALAPPDATA%\skyclimb\approvals.jsonl`. Op, role and ids; the
/// element name only with `--audit-names on`; never values, typed text or window titles.
fn log_path() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    Some(std::path::PathBuf::from(base).join("skyclimb").join("approvals.jsonl"))
}

fn log(r: &Request, decision: &str, via: &str) {
    if cfg!(test) {
        return;
    }
    let Some(path) = log_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let line = log_line(r, decision, via, AUDIT_NAMES.load(std::sync::atomic::Ordering::Relaxed));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

/// One approval log entry: op, role, ids and the decision; the element name only when
/// `names` is set.
fn log_line(r: &Request, decision: &str, via: &str, names: bool) -> serde_json::Value {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut line = serde_json::json!({
        "t": t, "id": format!("a{}", r.id), "op": r.binding.op, "role": r.role,
        "decision": decision, "via": via,
    });
    if names {
        line["name"] = serde_json::Value::String(r.name.chars().take(60).collect());
    }
    line
}

/// Logs a bypassed step (mode bypass), so the record still shows what ran without asking.
pub fn log_bypass(op: &str, role: &str, name: &str) {
    log(&bypass_request(op, role, name), "bypassed", "mode");
}

fn bypass_request(op: &str, role: &str, name: &str) -> Request {
    Request {
        id: 0,
        binding: Binding {
            win: WinId {
                hwnd: 0,
                pid: 0,
                started: 0,
            },
            key: None,
            op: op.into(),
            value: 0,
            detail: 0,
            context: 0,
            generation: 0,
        },
        what: String::new(),
        role: role.into(),
        name: name.into(),
        state: State::Used,
        via: None,
        nonce: 0,
        asked: Instant::now(),
    }
}

// ---------------------------------------------------------------------------
// The gate: runs inside the UIA job on the element's fresh state, right before dispatch
// ---------------------------------------------------------------------------

/// Prefixes of the `NotSent` reasons the gate returns, so the caller can tell them from other refusals.
pub const TAG_STOP: &str = "\u{1}stop";
pub const TAG_ASK: &str = "\u{1}ask:";
pub const TAG_REFUSE: &str = "\u{1}refuse:";
pub const TAG_NOT_APPROVED: &str = "\u{1}not-approved:";
pub const TAG_VOID: &str = "\u{1}void";

/// Everything the gate needs, captured before the UIA job so it can run there.
#[derive(Clone)]
pub struct Gate {
    pub mode: Mode,
    /// The op the step asked for; the gate classifies the op of the pattern it will call.
    pub op: &'static str,
    pub value: u64,
    pub newline: bool,
    pub chord: Option<Consequence>,
    /// For press: the class of the keys that physically go down.
    pub keys: Option<KeyClass>,
    pub title: String,
    /// Buttons of the window's last read, by form, for Enter in a field.
    pub forms: Arc<Forms>,
    pub drop: Option<String>,
    /// For drag: the drop target's key.
    pub drop_key: Option<Key>,
    pub win: WinId,
    /// The approval id the call presented, if any.
    pub presented: Option<u32>,
    pub store: Shared,
    pub stop: skyclimb_input::StopSignal,
    /// The stop generation when the call started: a stop since then ends the step.
    pub generation: u64,
    /// The chord has ctrl, alt or win (press).
    pub mods: bool,
    /// The dialogs of the window's last read: which keys sit in which, and their texts.
    pub dialogs: Arc<Dialogs>,
    /// Hash of the items selected in the window's last read.
    pub selected: u64,
    /// Changing steps per window.
    pub epochs: Epochs,
    /// The binding of the last Ask, so the question opened for it is bound to exactly what was
    /// classified (one record for the prompt, the check and the use).
    pub pending: Arc<Mutex<Option<(Binding, String, String)>>>,
    /// For type: the text holds control characters.
    pub controls: bool,
    /// The step can submit (Enter, Space, ctrl+enter, a newline): its form and dialog must be read
    /// fresh right before it (`gating::fresh_context`).
    pub needs_context: bool,
    /// That fresh read succeeded (always true when none is needed).
    pub context_known: bool,
    /// R4-7: the dialog context was read fresh for this step (a click on an affirmative or
    /// unnamed control needs it).
    pub dialog_fresh: bool,
    /// R4-7: the live selection could be identified (every selected item has a RuntimeId).
    pub selection_known: bool,
    /// R4-7: with an approval presented, reads the selection again at the consuming decision.
    pub reselect: Option<Arc<dyn Fn() -> Result<u64, String> + Send + Sync>>,
    /// An Ask on this step passed with an approval (shared by clones of the gate): keys split out of
    /// the approved text are covered by it.
    pub granted: Arc<std::sync::atomic::AtomicBool>,
}

/// Dialogs in a read: for each element key, the texts and buttons of the dialog it sits in.
#[derive(Debug, Default)]
pub struct Dialogs {
    pub of: std::collections::HashMap<Key, usize>,
    pub texts: Vec<Vec<String>>,
    /// R5-3: the button names of each dialog (same index as `texts`).
    pub buttons: Vec<Vec<String>>,
}

impl Dialogs {
    /// The texts of the dialog `key` sits in. With no key (a window-level step whose focus is not
    /// known) the newest dialog counts: keys sent to a window with a modal dialog open go there.
    pub fn texts_for(&self, key: Option<&Key>) -> &[String] {
        match key {
            Some(k) => self.of.get(k).and_then(|&i| self.texts.get(i)).map_or(&[], |v| v.as_slice()),
            None => self.texts.last().map_or(&[], |v| v.as_slice()),
        }
    }

    /// The button names of the dialog `key` sits in, chosen like `texts_for`.
    pub fn buttons_for(&self, key: Option<&Key>) -> &[String] {
        let i = match key {
            Some(k) => self.of.get(k).copied(),
            None => self.texts.len().checked_sub(1),
        };
        i.and_then(|i| self.buttons.get(i)).map_or(&[], |v| v.as_slice())
    }

    /// Adds a dialog and returns its index.
    pub fn push(&mut self) -> usize {
        self.texts.push(Vec::new());
        self.buttons.push(Vec::new());
        self.texts.len() - 1
    }
}

/// The lines of a read, enough to find the buttons of an element's own form.
#[derive(Debug, Default)]
pub struct Forms {
    /// (parent index, button name if the line is a button) per line.
    pub lines: Vec<(Option<usize>, Option<String>)>,
    pub index: std::collections::HashMap<Key, usize>,
}

/// How far up from a field its form reaches.
const FORM_HOPS: usize = 2;

impl Forms {
    /// Buttons in the field's own form: under its ancestor `FORM_HOPS` levels up. An element that is
    /// not in the read gets every button of the window.
    /// R4-2: no cap on how many: a consequential button past any limit still counts.
    pub fn buttons_for(&self, key: Option<&Key>) -> Vec<String> {
        let all = || self.lines.iter().filter_map(|(_, b)| b.clone()).collect();
        let Some(&i) = key.and_then(|k| self.index.get(k)) else {
            return all();
        };
        let mut top = i;
        for _ in 0..FORM_HOPS {
            match self.lines[top].0 {
                Some(p) => top = p,
                None => break,
            }
        }
        let under = |mut j: usize| {
            // Parents come before their children, so the walk up always ends.
            loop {
                if j == top {
                    return true;
                }
                match self.lines[j].0 {
                    Some(p) if p < j => j = p,
                    _ => return false,
                }
            }
        };
        self.lines
            .iter()
            .enumerate()
            .filter_map(|(j, (_, b))| b.as_ref().filter(|_| under(j)).cloned())
            .collect()
    }
}

/// The element a step acts on, as the gate sees it.
#[derive(Debug, Clone, Default)]
pub struct El {
    pub ct: i32,
    pub name: String,
    pub password: bool,
    pub key: Option<Key>,
    pub editable: bool,
    pub search: bool,
    /// A pattern that acts (R4-3).
    pub actionable: bool,
    /// Name, role or capabilities could not be read (R4-6).
    pub props_unknown: bool,
}

impl El {
    pub fn of(n: &crate::sys::uia::Node) -> El {
        El {
            ct: n.control_type,
            name: n.name.clone(),
            password: n.password,
            key: Some((n.runtime_id.clone(), n.control_type)),
            editable: editable_node(n),
            // R3-8: only an edit or combo box can be a search field.
            search: matches!(n.control_type, EDIT | COMBOBOX) && search_field(&n.name, &n.automation_id),
            actionable: n.has_invoke || n.has_toggle || n.has_selection_item || n.has_expand,
            props_unknown: n.props_failed || !n.caps_ok,
        }
    }

    /// A window-level step (close, launch).
    pub fn window() -> El {
        El::default()
    }

    pub fn named(name: &str) -> El {
        El {
            name: name.to_string(),
            ..El::default()
        }
    }
}

impl Gate {
    /// What an approval for `op` on `el` is bound to.
    pub fn binding_for(&self, el: &El, op: &str) -> Binding {
        self.binding_with(el, op, self.selected)
    }

    /// `binding_for` with the selection `selected` (read again at the consuming decision).
    pub(crate) fn binding_with(&self, el: &El, op: &str, selected: u64) -> Binding {
        let dialog = self.dialogs.texts_for(el.key.as_ref());
        let epoch = self
            .epochs
            .lock()
            .map(|e| e.get(&self.win.hwnd).copied().unwrap_or(0))
            .unwrap_or(u64::MAX);
        // R5-1: what the element is besides its name and role is bound too, so an approval shown for
        // one kind of control is void on another with the same name.
        let mut h = DefaultHasher::new();
        (
            detail_hash(&el.name, el.ct, self.drop.as_deref(), self.drop_key.as_ref(), dialog),
            el.password,
            el.editable,
            el.search,
            el.actionable,
            el.props_unknown,
        )
            .hash(&mut h);
        Binding {
            win: self.win,
            detail: h.finish(),
            context: context_hash(&self.title, selected, epoch),
            key: el.key.clone(),
            op: op.to_string(),
            value: self.value,
            generation: self.generation,
        }
    }

    /// R3-6: the items selected now, read live (`gating::live_selected`), in place of the last read's.
    /// A question already stashed is rebound to them, so the question and its use compare live state.
    pub fn set_selected(&mut self, sel: u64) {
        self.selected = sel;
        self.rebind_pending(sel);
    }

    /// Binds the stashed question to the selection `sel` (read live right before asking).
    pub fn rebind_pending(&self, sel: u64) {
        let epoch = self
            .epochs
            .lock()
            .map(|e| e.get(&self.win.hwnd).copied().unwrap_or(0))
            .unwrap_or(u64::MAX);
        if let Ok(mut p) = self.pending.lock()
            && let Some((b, _, _)) = p.as_mut()
        {
            b.context = context_hash(&self.title, sel, epoch);
        }
    }

    /// The verdict for `op` on `el`, without settling it (no approval used, no epoch counted).
    pub fn verdict_of(&self, el: &El, op: &str) -> Verdict {
        self.verdict(el, op)
    }

    /// `verdict_of` for a preliminary look that is decided again later (nothing logged).
    pub fn verdict_quiet(&self, el: &El, op: &str) -> Verdict {
        self.verdict_logged(el, op, false)
    }

    /// R5-1: the check before a preparatory focus for keys: a stop or a refusal ends the step now;
    /// an ask waits for the decision on the keys, made after focus and foreground on the element and
    /// form as they are then. Nothing is used up and nothing counts as a change.
    pub fn prepare(&self, n: &crate::sys::uia::Node, p: &crate::sys::uia::Pattern) -> Result<(), String> {
        if !self.stop.current(self.generation) {
            return Err(TAG_STOP.into());
        }
        match self.verdict_logged(&El::of(n), effective_op(self.op, p), false) {
            Verdict::Refuse(why) => Err(format!("{TAG_REFUSE}{why}")),
            _ => Ok(()),
        }
    }

    /// The probe for `op` on `el`.
    fn verdict(&self, el: &El, op: &str) -> Verdict {
        self.verdict_logged(el, op, true)
    }

    /// `verdict`; `log`: a bypassed ask is written to the approval log.
    fn verdict_logged(&self, el: &El, op: &str, log: bool) -> Verdict {
        let role = crate::outline::role(el.ct);
        let dialog = self.dialogs.texts_for(el.key.as_ref());
        let needs_form = self.newline || matches!(self.chord, Some(Consequence::MaySubmit | Consequence::Submits));
        let buttons = if needs_form {
            self.forms.buttons_for(el.key.as_ref())
        } else {
            Vec::new()
        };
        let probe = Probe {
            op,
            role,
            ct: el.ct,
            name: &el.name,
            password: el.password,
            editable: el.editable,
            search: el.search,
            chord: self.chord,
            keys: self.keys,
            newline: self.newline,
            title: &self.title,
            buttons: &buttons,
            drop: self.drop.as_deref(),
            dialog,
            dialog_buttons: self.dialogs.buttons_for(el.key.as_ref()),
            form_known: el.key.is_some(),
            mods: self.mods,
            controls: self.controls,
            context_known: self.context_known,
            actionable: el.actionable,
            props_unknown: el.props_unknown,
            dialog_unknown: !self.dialog_fresh,
            paste_wanted: paste_wanted(),
        };
        let v = classify(&probe, self.mode);
        if log && matches!(v, Verdict::Allow) && self.mode == Mode::Bypass && matches!(classify(&probe, Mode::Ask), Verdict::Ask(_)) {
            log_bypass(op, role, &el.name);
        }
        v
    }

    /// Ok to dispatch `op` on `el`, or a tagged reason. `consume`: the last check, right before the
    /// dispatch; an approval is used only then.
    pub fn check_el(&self, el: &El, op: &'static str, consume: bool) -> Result<(), String> {
        if !self.stop.current(self.generation) {
            return Err(TAG_STOP.into());
        }
        let v = self.verdict(el, op);
        self.settle(v, el, op, consume)
    }

    /// The step's own op on `n`, used up if approved (the final check).
    pub fn check_node(&self, n: &crate::sys::uia::Node) -> Result<(), String> {
        self.check_el(&El::of(n), self.op, true)
    }

    /// The op of the pattern this step will call on `n`.
    pub fn check_pattern(&self, n: &crate::sys::uia::Node, p: &crate::sys::uia::Pattern, consume: bool) -> Result<(), String> {
        self.check_el(&El::of(n), effective_op(self.op, p), consume)
    }

    /// Ok to dispatch under verdict `v`, or a tagged reason: an Ask passes only with a matching
    /// approval. A step that will run (`consume`) counts as a change in its window.
    pub fn settle(&self, v: Verdict, el: &El, op: &str, consume: bool) -> Result<(), String> {
        if !self.stop.current(self.generation) {
            return Err(TAG_STOP.into());
        }
        let ran = |me: &Self| {
            // R3-6: every step that runs counts, focus, scroll and expand included: each can change
            // what a later key or click lands on.
            if consume && let Ok(mut e) = me.epochs.lock() {
                *e.entry(me.win.hwnd).or_insert(0) += 1;
            }
        };
        match v {
            Verdict::Allow => {
                ran(self);
                Ok(())
            }
            Verdict::Refuse(why) => Err(format!("{TAG_REFUSE}{why}")),
            Verdict::Ask(why) => {
                let Some(id) = self.presented else {
                    self.stash(self.binding_for(el, op), el, op);
                    return Err(format!("{TAG_ASK}{why}"));
                };
                // R4-7: an approval is used only on a selection known now, read again right at
                // the consuming decision (the pointer may have moved meanwhile).
                if !self.selection_known {
                    return Err(format!("{TAG_REFUSE}{}", crate::gating::SELECTION_UNKNOWN));
                }
                let b = match (&self.reselect, consume) {
                    (Some(f), true) => match f() {
                        Ok(sel) => self.binding_with(el, op, sel),
                        Err(_) => return Err(format!("{TAG_REFUSE}{}", crate::gating::SELECTION_UNKNOWN)),
                    },
                    _ => self.binding_for(el, op),
                };
                let r = self.store.lock().map(|mut s| s.check(id, &b, consume));
                match r {
                    Ok(Check::Granted) => {
                        self.granted.store(true, std::sync::atomic::Ordering::SeqCst);
                        ran(self);
                        Ok(())
                    }
                    Ok(Check::Void) => {
                        self.stash(b, el, op);
                        Err(format!("{TAG_VOID}{why}"))
                    }
                    Ok(Check::NotApproved(m)) => Err(format!("{TAG_NOT_APPROVED}{m}")),
                    Err(_) => Err(format!("{TAG_NOT_APPROVED}not approved: approval store unavailable")),
                }
            }
        }
    }

    fn stash(&self, b: Binding, el: &El, op: &str) {
        if let Ok(mut p) = self.pending.lock() {
            *p = Some((b, el.name.clone(), op.to_string()));
        }
    }

    /// The binding, element name and op of the last Ask, taken once.
    pub fn take_pending(&self) -> Option<(Binding, String, String)> {
        self.pending.lock().ok().and_then(|mut p| p.take())
    }
}

/// What a gate refusal means for the step.
#[derive(Debug, PartialEq, Eq)]
pub enum Gated {
    Stop,
    Ask(String),
    Refuse(String),
    NotApproved(String),
    /// The presented approval was for something else; the step needs a new one.
    Void(String),
}

pub fn gated(reason: &str) -> Option<Gated> {
    if reason == TAG_STOP {
        return Some(Gated::Stop);
    }
    if let Some(r) = reason.strip_prefix(TAG_ASK) {
        return Some(Gated::Ask(r.into()));
    }
    if let Some(r) = reason.strip_prefix(TAG_REFUSE) {
        return Some(Gated::Refuse(r.into()));
    }
    if let Some(r) = reason.strip_prefix(TAG_NOT_APPROVED) {
        return Some(Gated::NotApproved(r.into()));
    }
    reason.strip_prefix(TAG_VOID).map(|r| Gated::Void(r.into()))
}

/// Button names in a read: `button "Send"` lines.
#[cfg(test)]
pub fn button_names<'a>(bodies: impl Iterator<Item = &'a str>) -> Vec<String> {
    bodies
        .filter_map(|b| b.strip_prefix("button \""))
        .filter_map(|rest| rest.split('"').next())
        .map(str::to_string)
        .take(64)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn click(role: &str, name: &str) -> Verdict {
        classify(
            &Probe {
                op: "click",
                role,
                name,
                ..Default::default()
            },
            Mode::Ask,
        )
    }

    fn asks(v: &Verdict) -> bool {
        matches!(v, Verdict::Ask(_))
    }

    #[test]
    fn consequential_names() {
        for n in [
            "Send",
            "&Send",
            "Send now",
            "Send feedback",
            "Resend code",
            "Submit",
            "Submit order",
            "Post",
            "Publish",
            "Pay",
            "Pay now",
            "Make payment",
            "Buy now",
            "Purchase",
            "Place order",
            "Confirm order",
            "Delete",
            "Delete all",
            "Remove",
            "Remove filter",
            "Erase",
            "Format",
            "Uninstall",
            "Sign out",
            "Log out",
            "Discard",
            "Discard changes",
            "Don't save",
            "Don\u{2019}t Save",
            "Do not save",
            "Empty Recycle Bin",
            "Transfer funds",
            "Share",
            "Checkout",
            "Reset",
        ] {
            assert!(asks(&click("button", n)), "{n} should ask");
        }
        assert!(asks(&click("hyperlink", "Send feedback")), "a link is consequential too");
    }

    #[test]
    fn harmless_names() {
        for n in [
            "OK",
            "Cancel",
            "Open dialog",
            "Dup",
            "Show later",
            "Late",
            "Confirm",
            "Remember",
            "Yes",
            "No",
            "Settings",
            "Display",
            "Postcode",
            "Shared with me",
            "Formatting",
            "Payee name",
            "Repay later",
            "Save",
            "Hide late",
        ] {
            assert_eq!(click("button", n), Verdict::Allow, "{n} should pass");
        }
    }

    #[test]
    fn format_field_is_a_setting() {
        let select = |ct, name| {
            classify(
                &Probe {
                    op: "select",
                    ct,
                    name,
                    ..Default::default()
                },
                Mode::Ask,
            )
        };
        assert_eq!(select(COMBOBOX, "Format:"), Verdict::Allow);
        assert!(asks(&select(50000, "Format")));
        // A combo box picks a value: its name alone does not ask (MN-4).
        assert_eq!(select(COMBOBOX, "Delete after"), Verdict::Allow);
    }

    #[test]
    fn close_with_unsaved_changes() {
        let p = Probe {
            op: "click",
            role: "button",
            name: "Close",
            title: "*notes.txt - Editor",
            ..Default::default()
        };
        assert!(asks(&classify(&p, Mode::Ask)));
        let p = Probe {
            title: "notes.txt - Editor",
            ..p
        };
        assert_eq!(classify(&p, Mode::Ask), Verdict::Allow);
        assert!(unsaved_title("report.docx \u{25CF} Modified"));
        assert!(!unsaved_title("Inbox"));
    }

    #[test]
    fn keys() {
        let press = |chord, ct, buttons: &[String]| {
            classify(
                &Probe {
                    op: "press",
                    chord: Some(chord),
                    keys: Some(match chord {
                        Consequence::Deletes => KeyClass::Erase,
                        Consequence::MaySubmit => KeyClass::Enter,
                        _ => KeyClass::Unknown,
                    }),
                    ct,
                    editable: ct == EDIT,
                    buttons,
                    context_known: true,
                    ..Default::default()
                },
                Mode::Ask,
            )
        };
        // Delete in a text field edits text; elsewhere it deletes things.
        assert_eq!(press(Consequence::Deletes, EDIT, &[]), Verdict::Allow);
        assert!(asks(&press(Consequence::Deletes, 50007, &[])));
        assert!(asks(&press(Consequence::DeletesPermanently, EDIT, &[])));
        assert!(asks(&press(Consequence::Submits, EDIT, &[])));
        // Enter in a field: only when the form has a consequential button.
        assert_eq!(press(Consequence::MaySubmit, EDIT, &["OK".into(), "Cancel".into()]), Verdict::Allow);
        assert!(asks(&press(Consequence::MaySubmit, EDIT, &["Send".into()])));
        assert!(asks(&press(Consequence::ClosesWindow, 0, &[])));
        assert!(matches!(press(Consequence::Shell, 0, &[]), Verdict::Refuse(_)));
        assert!(matches!(press(Consequence::SwitchesWindow, 0, &[]), Verdict::Refuse(_)));
    }

    #[test]
    fn passwords_refused_at_the_strict_levels_typed_in_bypass() {
        for op in ["type", "set"] {
            let p = Probe {
                op,
                password: true,
                editable: true,
                ..Default::default()
            };
            for mode in [Mode::Ask, Mode::Strict] {
                assert!(matches!(classify(&p, mode), Verdict::Refuse(_)), "{op} {mode:?}");
            }
            // Typing a password the user asked for is fine in bypass; reading it back never is
            // (that rule is in the reads).
            assert_eq!(classify(&p, Mode::Bypass), Verdict::Allow, "{op}");
        }
    }

    #[test]
    fn modes() {
        assert_eq!(
            classify(
                &Probe {
                    op: "click",
                    name: "Send",
                    ..Default::default()
                },
                Mode::Bypass
            ),
            Verdict::Allow
        );
        let t = Probe {
            op: "type",
            ct: EDIT,
            editable: true,
            ..Default::default()
        };
        assert_eq!(classify(&t, Mode::Ask), Verdict::Allow);
        assert!(asks(&classify(&t, Mode::Strict)));
        let l = Probe {
            op: "launch",
            ..Default::default()
        };
        assert_eq!(classify(&l, Mode::Ask), Verdict::Allow);
        assert!(asks(&classify(&l, Mode::Strict)));
        assert!(asks(&classify(
            &Probe {
                op: "close",
                ..Default::default()
            },
            Mode::Ask
        )));
        let d = Probe {
            op: "drag",
            drop: Some("Recycle Bin"),
            ..Default::default()
        };
        assert!(asks(&classify(&d, Mode::Ask)));
        assert_eq!(
            classify(
                &Probe {
                    drop: Some("Folder A"),
                    ..d
                },
                Mode::Ask
            ),
            Verdict::Allow
        );
    }

    #[test]
    fn secrets_in_text() {
        for t in [
            "Type your password here",
            "Enter the code from the SMS",
            "Your PIN",
            "one-time passcode",
            "verification code",
            "CVV",
        ] {
            assert!(asks_for_secret(t), "{t}");
        }
        for t in ["Click Send", "Open the Settings", "Source code view", "Spin the wheel"] {
            assert!(!asks_for_secret(t), "{t}");
        }
    }

    fn binding(op: &str, v: Option<&str>) -> Binding {
        Binding {
            win: WinId {
                hwnd: 1,
                pid: 2,
                started: 3,
            },
            key: Some((vec![4, 5], 50000)),
            op: op.into(),
            value: value_hash(v),
            detail: 7,
            context: 0,
            generation: 0,
        }
    }

    #[test]
    fn approvals_are_bound_and_single_use() {
        let mut s = Store::default();
        let id = s.open(binding("click", None), "click button \"Send\"".into(), "button", "Send");
        assert_eq!(
            s.check(id, &binding("click", None), true),
            Check::NotApproved(format!("not approved: a{id} is still waiting for the user"))
        );
        assert!(s.decide(id, true, "test").is_ok());
        assert!(s.decide(id, false, "test").is_err(), "decided once");
        assert_eq!(s.check(id, &binding("click", None), true), Check::Granted);
        assert!(
            matches!(s.check(id, &binding("click", None), true), Check::NotApproved(_)),
            "used once"
        );
        // A different value voids it.
        let id = s.open(binding("type", Some("a")), "type".into(), "edit", "Message");
        s.decide(id, true, "test").unwrap();
        assert_eq!(s.check(id, &binding("type", Some("b")), true), Check::Void);
        assert!(matches!(s.check(id, &binding("type", Some("a")), true), Check::NotApproved(_)));
        // Denied stays denied; a newer request voids an older waiting one.
        let a = s.open(binding("click", None), "x".into(), "button", "Delete");
        s.decide(a, false, "test").unwrap();
        assert!(matches!(s.check(a, &binding("click", None), true), Check::NotApproved(m) if m.contains("denied")));
        let b = s.open(binding("click", None), "y".into(), "button", "Send");
        let c = s.open(binding("click", None), "z".into(), "button", "Send");
        assert_eq!(s.get(b).map(|r| r.state), Some(State::Void));
        assert_eq!(s.waiting(), Some(c));
        assert_eq!(parse_id("a12"), Some(12));
        assert_eq!(parse_id("12"), None);
    }

    pub(crate) fn test_gate(op: &'static str) -> Gate {
        Gate {
            mode: Mode::Ask,
            op,
            value: value_hash(None),
            newline: false,
            chord: None,
            keys: None,
            title: "Compose".into(),
            forms: Arc::new(Forms::default()),
            drop: None,
            win: WinId {
                hwnd: 1,
                pid: 2,
                started: 3,
            },
            presented: None,
            store: Shared::default(),
            stop: skyclimb_input::StopSignal::new(),
            generation: 0,
            drop_key: None,
            mods: false,
            dialogs: Arc::new(Dialogs::default()),
            selected: 0,
            epochs: Epochs::default(),
            pending: Arc::default(),
            controls: false,
            needs_context: false,
            context_known: true,
            dialog_fresh: true,
            selection_known: true,
            reselect: None,
            granted: Arc::default(),
        }
    }

    fn el(ct: i32, name: &str, key: Option<Key>) -> El {
        El {
            ct,
            name: name.into(),
            key,
            ..El::default()
        }
    }

    /// Opens a request from the gate's stashed binding (as `GateCfg::ask` does) and approves it.
    fn approve_pending(g: &Gate) -> u32 {
        let (b, name, _) = g.take_pending().expect("an Ask stashes its binding");
        let mut s = g.store.lock().unwrap();
        let id = s.open(b, "x".into(), "button", &name);
        s.decide(id, true, "test").unwrap();
        id
    }

    #[test]
    fn gate_tags_round_trip() {
        let g = test_gate("click");
        let key = Some((vec![4, 5], 50000));
        assert_eq!(g.check_el(&el(50000, "OK", key.clone()), "click", true), Ok(()));
        let e = g.check_el(&el(50000, "Send", key.clone()), "click", true).unwrap_err();
        assert_eq!(gated(&e), Some(Gated::Ask("button \"send\"".into())));
        let id = approve_pending(&g);
        let g2 = Gate {
            presented: Some(id),
            ..g.clone()
        };
        assert_eq!(g2.check_el(&el(50000, "Send", key.clone()), "click", true), Ok(()));
        // Used: presenting it again is not approved.
        assert!(matches!(
            gated(&g2.check_el(&el(50000, "Send", key.clone()), "click", true).unwrap_err()),
            Some(Gated::NotApproved(_))
        ));
        // A different element voids a fresh approval.
        let _ = g.check_el(&el(50000, "Send", key.clone()), "click", true);
        let id = approve_pending(&g);
        let g3 = Gate {
            presented: Some(id),
            ..g.clone()
        };
        assert!(matches!(
            gated(&g3.check_el(&el(50000, "Send", Some((vec![9], 50000))), "click", true).unwrap_err()),
            Some(Gated::Void(_))
        ));
        g.stop.trip(skyclimb_input::StopSource::Programmatic);
        assert_eq!(gated(&g.check_el(&El::window(), "click", true).unwrap_err()), Some(Gated::Stop));
        assert_eq!(
            button_names(["button \"Send\"", "edit \"To\"", "button \"OK\" [focused]"].into_iter()),
            vec!["Send", "OK"]
        );
    }

    fn press_gate(chord: &str) -> Gate {
        let c = skyclimb_input::parse_chord(chord)
            .unwrap()
            .effective(&skyclimb_input::UsLayout)
            .unwrap();
        Gate {
            chord: c.consequence(),
            keys: Some(key_class(&c)),
            value: value_hash(Some(&c.canonical())),
            needs_context: true,
            context_known: true,
            ..test_gate("press")
        }
    }

    fn node(ct: i32, id: i32, name: &str) -> crate::sys::uia::Node {
        crate::sys::uia::Node {
            control_type: ct,
            runtime_id: vec![id],
            name: name.into(),
            caps_ok: true,
            focusable: true,
            ..Default::default()
        }
    }

    #[test]
    fn r5_1_keys_are_decided_on_the_element_after_focus() {
        // The review's sequence: a button named Next renames itself Delete account on focus and
        // keeps its RuntimeId and role. Before focus only a refusal or a stop ends the step.
        let g = press_gate("enter");
        let mut next = node(50000, 7, "Next");
        next.has_invoke = true;
        assert_eq!(g.prepare(&next, &crate::sys::uia::Pattern::Focus), Ok(()));
        assert_eq!(g.check_el(&El::of(&next), "press", false), Ok(()), "Next alone is harmless");
        // After focus the element is read again and the keys are decided on what it is now.
        let mut renamed = next.clone();
        renamed.name = "Delete account".into();
        let e = g.check_el(&El::of(&renamed), "press", true).unwrap_err();
        assert!(matches!(gated(&e), Some(Gated::Ask(m)) if m.contains("delete")), "{e}");
        // An approval of that question covers exactly that state ...
        let id = approve_pending(&g);
        let g2 = Gate {
            presented: Some(id),
            ..g.clone()
        };
        assert_eq!(g2.check_el(&El::of(&renamed), "press", false), Ok(()));
        // ... and is void when the element differs at use: another name, or the same name on a
        // control that does something else.
        let mut other = renamed.clone();
        other.has_value = true;
        other.read_only = Some(false);
        assert!(matches!(
            gated(&g2.check_el(&El::of(&other), "press", true).unwrap_err()),
            Some(Gated::Void(_))
        ));
        let _ = g.check_el(&El::of(&renamed), "press", true);
        let id = approve_pending(&g);
        let g3 = Gate {
            presented: Some(id),
            ..g.clone()
        };
        let mut again = renamed.clone();
        again.name = "Delete everything".into();
        assert!(matches!(
            gated(&g3.check_el(&El::of(&again), "press", true).unwrap_err()),
            Some(Gated::Void(_))
        ));
        // A refusal before focus ends the step there: a chord that acts outside the window (at
        // this level; paste is never refused).
        let switch = press_gate("alt+tab");
        assert!(matches!(
            gated(&switch.prepare(&next, &crate::sys::uia::Pattern::Focus).unwrap_err()),
            Some(Gated::Refuse(_))
        ));
        assert_eq!(press_gate("ctrl+v").prepare(&next, &crate::sys::uia::Pattern::Focus), Ok(()));
        // A stop too.
        g.stop.trip(skyclimb_input::StopSource::Programmatic);
        assert_eq!(
            gated(&g.prepare(&next, &crate::sys::uia::Pattern::Focus).unwrap_err()),
            Some(Gated::Stop)
        );
    }

    #[test]
    fn r5_1_enter_is_decided_on_the_form_read_after_focus() {
        // An edit whose focus installs a default Send button: the form read before focus has none,
        // the one read after focus (the only one now) has it, and Enter asks.
        let mut edit = node(50004, 2, "Subject");
        edit.has_value = true;
        edit.read_only = Some(false);
        edit.depth = 1;
        let before = vec![node(50033, 1, "Form"), edit.clone()];
        let mut after = before.clone();
        let mut send = node(50000, 3, "Send");
        send.depth = 1;
        after.push(send);
        let mut g = press_gate("enter");
        let (f, d, ok) = crate::gating::context_from_nodes(&before, false);
        (g.forms, g.dialogs, g.context_known) = (Arc::new(f), Arc::new(d), ok);
        assert_eq!(g.check_el(&El::of(&edit), "press", false), Ok(()));
        let (f, d, ok) = crate::gating::context_from_nodes(&after, false);
        (g.forms, g.dialogs, g.context_known) = (Arc::new(f), Arc::new(d), ok);
        assert!(matches!(gated(&g.check_el(&El::of(&edit), "press", true).unwrap_err()), Some(Gated::Ask(m)) if m.contains("Send")));
    }

    #[test]
    fn an_approval_is_checked_twice_but_used_once() {
        // MN-2: with a pointer the gate runs before the pointer moves and again right before the
        // dispatch. The first check must not use the approval up, or the second would refuse it.
        let g = test_gate("click");
        let send = el(50000, "Send", Some((vec![4, 5], 50000)));
        let _ = g.check_el(&send, "click", true);
        let id = approve_pending(&g);
        let g2 = Gate {
            presented: Some(id),
            ..g.clone()
        };
        assert_eq!(g2.check_el(&send, "click", false), Ok(()), "the check before the pointer moves");
        assert_eq!(g2.check_el(&send, "click", true), Ok(()), "the check right before dispatch");
        assert!(matches!(
            gated(&g2.check_el(&send, "click", true).unwrap_err()),
            Some(Gated::NotApproved(m)) if m.contains("already used")
        ));
        // The element changed between the two checks: void, nothing dispatched.
        let _ = g.check_el(&send, "click", true);
        let id = approve_pending(&g);
        let g3 = Gate {
            presented: Some(id),
            ..g.clone()
        };
        assert_eq!(g3.check_el(&send, "click", false), Ok(()));
        let renamed = el(50000, "Send all", Some((vec![4, 5], 50000)));
        assert!(matches!(
            gated(&g3.check_el(&renamed, "click", true).unwrap_err()),
            Some(Gated::Void(_))
        ));
    }

    #[test]
    fn a_launch_approval_binds_what_was_asked() {
        // MN-1: the question for a launch is opened from the binding the gate classified (the app's
        // name), so approving it lets that same launch run, and only that one.
        let mut g = test_gate("launch");
        g.value = value_hash(Some("Tool|C:\\tools\\tool.exe|--run x"));
        let app = El::named("Tool");
        let v = launch_verdict("Tool", r"C:\tools\tool.exe", "--run x", Mode::Ask);
        assert!(matches!(
            gated(&g.settle(v.clone(), &app, "launch", true).unwrap_err()),
            Some(Gated::Ask(_))
        ));
        let (b, name, op) = g.take_pending().unwrap();
        assert_eq!((name.as_str(), op.as_str()), ("Tool", "launch"));
        assert_eq!(b, g.binding_for(&app, "launch"));
        let id = {
            let mut s = g.store.lock().unwrap();
            let id = s.open(b, "start Tool".into(), "app", "Tool");
            s.decide(id, true, "test").unwrap();
            id
        };
        let g2 = Gate {
            presented: Some(id),
            ..g.clone()
        };
        assert_eq!(g2.settle(v.clone(), &app, "launch", true), Ok(()));
        // Another program with the same approval: void.
        let id = {
            let _ = g.settle(v.clone(), &app, "launch", true);
            approve_pending(&g)
        };
        let mut g3 = Gate {
            presented: Some(id),
            ..g.clone()
        };
        g3.value = value_hash(Some("Tool|C:\\tools\\other.exe|--run x"));
        assert!(matches!(
            gated(&g3.settle(v, &app, "launch", true).unwrap_err()),
            Some(Gated::Void(_))
        ));
    }

    #[test]
    fn another_step_in_the_window_voids_a_waiting_approval() {
        // HN-4: approve "click Send", then the model changes the message before using it.
        let g = test_gate("click");
        let send = el(50000, "Send", Some((vec![4, 5], 50000)));
        let _ = g.check_el(&send, "click", true);
        let id = approve_pending(&g);
        // Another changing step runs in the same window.
        let body = El {
            ct: EDIT,
            name: "Message".into(),
            editable: true,
            key: Some((vec![7], EDIT)),
            ..El::default()
        };
        assert_eq!(g.check_el(&body, "set", true), Ok(()));
        let g2 = Gate {
            presented: Some(id),
            ..g.clone()
        };
        assert!(matches!(
            gated(&g2.check_el(&send, "click", true).unwrap_err()),
            Some(Gated::Void(_))
        ));
        // So does a new window title (another conversation open in the same window).
        let _ = g.check_el(&send, "click", true);
        let id = approve_pending(&g);
        let g3 = Gate {
            presented: Some(id),
            title: "Compose: to someone else".into(),
            ..g.clone()
        };
        assert!(matches!(
            gated(&g3.check_el(&send, "click", true).unwrap_err()),
            Some(Gated::Void(_))
        ));
        // R3-6: focus, scroll and expand are changes too.
        for op in ["focus", "scroll", "expand"] {
            let _ = g.check_el(&send, "click", true);
            let id = approve_pending(&g);
            assert_eq!(g.check_el(&body, op, true), Ok(()));
            let g4 = Gate {
                presented: Some(id),
                ..g.clone()
            };
            assert!(
                matches!(gated(&g4.check_el(&send, "click", true).unwrap_err()), Some(Gated::Void(_))),
                "{op} in between voids it"
            );
        }
        // A selection that changed between the question and its use voids it, with identical labels:
        // the binding holds the live RuntimeIds' hash, set by `set_selected`.
        let mut ga = g.clone();
        ga.set_selected(11);
        let _ = ga.check_el(&send, "click", true);
        let id = approve_pending(&ga);
        let mut gb = Gate {
            presented: Some(id),
            ..ga.clone()
        };
        gb.set_selected(12);
        assert!(matches!(
            gated(&gb.check_el(&send, "click", true).unwrap_err()),
            Some(Gated::Void(_))
        ));
        // The same selection read again passes.
        let _ = ga.check_el(&send, "click", true);
        let id = approve_pending(&ga);
        let mut gc = Gate {
            presented: Some(id),
            ..ga.clone()
        };
        gc.set_selected(11);
        assert_eq!(gc.check_el(&send, "click", true), Ok(()));
    }

    #[test]
    fn set_value_meets_the_password_and_strict_rules_whatever_op_was_asked() {
        // CR-1: "select" on an editable combo box calls Value.SetValue: it is classified as set.
        use crate::sys::uia::{Node, Pattern};
        let combo = Node {
            control_type: COMBOBOX,
            name: "Format".into(),
            has_value: true,
            password: true,
            runtime_id: vec![3],
            ..Default::default()
        };
        assert_eq!(effective_op("select", &Pattern::SetValue("x".into())), "set");
        assert_eq!(effective_op("click", &Pattern::Expand), "expand");
        assert_eq!(effective_op("type", &Pattern::SetValue("x".into())), "set");
        let g = test_gate("select");
        assert!(matches!(
            gated(&g.check_pattern(&combo, &Pattern::SetValue("x".into()), true).unwrap_err()),
            Some(Gated::Refuse(m)) if m.contains("password")
        ));
        let mut strict = test_gate("select");
        strict.mode = Mode::Strict;
        let plain = Node { password: false, ..combo };
        assert!(matches!(
            gated(&strict.check_pattern(&plain, &Pattern::SetValue("x".into()), true).unwrap_err()),
            Some(Gated::Ask(_))
        ));
        // ExpandCollapse stays free even on a consequential name.
        let del = Node {
            control_type: 50011,
            name: "Delete".into(),
            has_expand: true,
            password: false,
            runtime_id: vec![5],
            ..Default::default()
        };
        assert_eq!(g.check_pattern(&del, &Pattern::Expand, true), Ok(()));
        assert!(g.check_pattern(&del, &Pattern::Invoke, true).is_err());
    }

    fn probe_click<'a>(name: &'a str, dialog: &'a [String]) -> Probe<'a> {
        Probe {
            op: "click",
            role: "button",
            ct: 50000,
            name,
            dialog,
            ..Default::default()
        }
    }

    #[test]
    fn other_languages_ask() {
        for n in [
            "Löschen",
            "Endgültig löschen",
            "Senden",
            "Supprimer",
            "Envoyer",
            "Eliminar",
            "Enviar",
            "Excluir",
            "Elimina",
            "Verwijderen",
            "Usuń",
            "Sil",
            "Удалить",
            "Отправить",
            "削除",
            "送信する",
            "删除",
            "삭제",
            "हटाएं",
        ] {
            assert!(asks(&click("button", n)), "{n} should ask");
        }
    }

    #[test]
    fn paste_is_never_refused_and_asks_only_where_the_level_says() {
        // What the user's request said: not told, asked for pasting, or something else.
        for wanted in [None, Some(true), Some(false)] {
            for n in ["Paste", "Paste special", "Einfügen", "Coller", "Pegar", "貼り付け", "粘贴"] {
                let p = Probe {
                    op: "click",
                    role: "menu item",
                    ct: 50011,
                    name: n,
                    paste_wanted: wanted,
                    ..Default::default()
                };
                assert_eq!(classify(&p, Mode::Bypass), Verdict::Allow, "{n} bypass");
                assert!(asks(&classify(&p, Mode::Strict)), "{n} always asks");
                let ask = classify(&p, Mode::Ask);
                if wanted == Some(false) {
                    assert!(asks(&ask), "{n}: the request did not mention pasting");
                } else {
                    assert_eq!(ask, Verdict::Allow, "{n} {wanted:?}");
                }
            }
            for (chord, keys) in [("ctrl+v", KeyClass::Unknown), ("shift+insert", KeyClass::Unknown)] {
                let p = Probe {
                    op: "press",
                    chord: Some(Consequence::Pastes),
                    keys: Some(keys),
                    mods: true,
                    ct: DOCUMENT,
                    editable: true,
                    paste_wanted: wanted,
                    ..Default::default()
                };
                assert_eq!(classify(&p, Mode::Bypass), Verdict::Allow, "{chord}");
                assert!(asks(&classify(&p, Mode::Strict)), "{chord}");
                assert_eq!(asks(&classify(&p, Mode::Ask)), wanted == Some(false), "{chord} {wanted:?}");
                assert!(!matches!(classify(&p, Mode::Ask), Verdict::Refuse(_)));
            }
        }
        // skyclimb's own chords stay out at every level.
        for mode in [Mode::Ask, Mode::Bypass, Mode::Strict] {
            let p = Probe {
                op: "press",
                chord: Some(Consequence::SkyclimbControl),
                ..Default::default()
            };
            assert!(matches!(classify(&p, mode), Verdict::Refuse(_)), "approval chords are never sent");
        }
    }

    #[test]
    fn the_request_words_say_whether_pasting_was_asked_for() {
        for t in [
            "paste the image from WhatsApp into Word",
            "copy this photo",
            "Copy the link and send it",
            "put what's on the clipboard here",
            "cut that paragraph",
            "füge es ein, Einfügen bitte",
        ] {
            assert!(mentions_clipboard(t), "{t}");
        }
        for t in ["open Word", "send the report", "type hello", "scroll down"] {
            assert!(!mentions_clipboard(t), "{t}");
        }
    }

    #[test]
    fn bypass_holds_nothing_back() {
        // Every rule that used to refuse or ask, in bypass.
        let paste = vec!["Paste".to_string()];
        let texts = vec!["Delete 3 files permanently?".to_string(), "Paste".to_string()];
        let mut cases: Vec<Probe> = vec![
            press_probe("ctrl+v", DOCUMENT, true, &[], &[]),
            press_probe("shift+insert", EDIT, true, &[], &[]),
            press_probe("enter", EDIT, true, &paste, &[]),
            press_probe("alt+tab", EDIT, true, &[], &[]),
            press_probe("win+r", 50033, false, &[], &[]),
            press_probe("win+d", 50033, false, &[], &[]),
            press_probe("alt+f4", 50033, false, &[], &[]),
            press_probe("f5", 50033, false, &[], &[]),
            press_probe("ctrl+s", EDIT, true, &[], &[]),
            press_probe("d", 50008, false, &[], &[]),
            press_probe("delete", 50008, false, &[], &[]),
            press_probe("ctrl+enter", EDIT, true, &[], &[]),
        ];
        let mut in_dialog = press_probe("enter", EDIT, true, &[], &texts);
        in_dialog.dialog_buttons = &paste;
        cases.push(in_dialog);
        let mut unread = press_probe("enter", EDIT, true, &paste, &[]);
        unread.context_known = false;
        cases.push(unread);
        cases.push(probe_click("Paste", &[]));
        cases.push(probe_click("Send", &[]));
        cases.push(probe_click("OK", &texts));
        cases.push(Probe {
            op: "type",
            ct: 50000,
            role: "button",
            ..Default::default()
        });
        cases.push(Probe {
            op: "type",
            ct: EDIT,
            editable: true,
            newline: true,
            controls: true,
            buttons: &paste,
            form_known: true,
            ..Default::default()
        });
        cases.push(Probe {
            op: "drag",
            drop: Some("Recycle Bin"),
            ..Default::default()
        });
        cases.push(Probe {
            op: "open",
            ct: LISTITEM,
            name: "setup.exe",
            ..Default::default()
        });
        cases.push(Probe {
            op: "close",
            title: "*Draft",
            ..Default::default()
        });
        cases.push(Probe {
            op: "click",
            props_unknown: true,
            ..Default::default()
        });
        for p in &cases {
            assert_eq!(classify(p, Mode::Bypass), Verdict::Allow, "{p:?}");
        }
        assert_eq!(
            launch_verdict("Tool", r"C:\tools\tool.exe", "--run x", Mode::Bypass),
            Verdict::Allow
        );
    }

    #[test]
    fn keys_on_a_button_are_a_click() {
        let press = |chord, name: &str, dialog: &[String]| {
            classify(
                &Probe {
                    op: "press",
                    role: "button",
                    ct: 50000,
                    name,
                    chord: Some(chord),
                    keys: Some(if chord == Consequence::MaySubmit {
                        KeyClass::Enter
                    } else {
                        KeyClass::Printable
                    }),
                    dialog,
                    context_known: true,
                    ..Default::default()
                },
                Mode::Ask,
            )
        };
        assert!(asks(&press(Consequence::Activates, "Delete", &[])));
        assert!(asks(&press(Consequence::MaySubmit, "Send", &[])));
        assert!(asks(&press(Consequence::Activates, "Löschen", &[])));
        assert_eq!(press(Consequence::Activates, "Dup", &[]), Verdict::Allow);
        let d: Vec<String> = vec!["Delete 3 files permanently?".into(), "OK".into(), "Cancel".into()];
        assert!(asks(&press(Consequence::MaySubmit, "OK", &d)));
        assert_eq!(press(Consequence::Activates, "Cancel", &d), Verdict::Allow);
    }

    #[test]
    fn dialog_context() {
        let d: Vec<String> = vec!["Delete 3 files permanently?".into(), "OK".into(), "Cancel".into()];
        assert!(asks(&classify(&probe_click("OK", &d), Mode::Ask)), "OK in a delete dialog");
        assert!(
            asks(&classify(&probe_click("", &d), Mode::Ask)),
            "an unnamed button in a delete dialog"
        );
        assert!(asks(&classify(&probe_click("Ja", &d), Mode::Ask)));
        assert!(asks(&classify(&probe_click("はい", &d), Mode::Ask)));
        assert_eq!(classify(&probe_click("Cancel", &d), Mode::Ask), Verdict::Allow);
        let calm: Vec<String> = vec!["Settings saved".into(), "OK".into()];
        assert_eq!(classify(&probe_click("OK", &calm), Mode::Ask), Verdict::Allow);
        assert_eq!(classify(&probe_click("OK", &[]), Mode::Ask), Verdict::Allow);
        let fr: Vec<String> = vec!["Voulez-vous supprimer ce fichier ?".into(), "Oui".into(), "Non".into()];
        assert!(asks(&classify(&probe_click("Oui", &fr), Mode::Ask)));
        // Enter and accelerators in such a dialog.
        let p = Probe {
            op: "press",
            chord: Some(Consequence::MaySubmit),
            keys: Some(KeyClass::Enter),
            dialog: &d,
            context_known: true,
            ..Default::default()
        };
        assert!(asks(&classify(&p, Mode::Ask)));
        let p = Probe {
            op: "press",
            mods: true,
            keys: Some(KeyClass::Free),
            dialog: &d,
            ..Default::default()
        };
        assert!(asks(&classify(&p, Mode::Ask)));
        let p = Probe {
            op: "press",
            mods: true,
            keys: Some(KeyClass::Free),
            ..Default::default()
        };
        assert_eq!(classify(&p, Mode::Ask), Verdict::Allow);
        assert!(asks(&classify(&p, Mode::Strict)), "strict asks for shortcuts");
        let set = Probe {
            op: "set",
            ..Default::default()
        };
        assert_eq!(classify(&set, Mode::Ask), Verdict::Allow);
        assert!(asks(&classify(&set, Mode::Strict)), "strict asks for set");
    }

    #[test]
    fn keys_into_password_fields_are_refused_except_in_bypass() {
        let p = Probe {
            op: "press",
            password: true,
            ct: EDIT,
            ..Default::default()
        };
        assert!(matches!(classify(&p, Mode::Ask), Verdict::Refuse(_)));
        assert_eq!(classify(&p, Mode::Bypass), Verdict::Allow);
        let enter = Probe {
            chord: Some(Consequence::MaySubmit),
            keys: Some(KeyClass::Enter),
            context_known: true,
            ..p
        };
        for mode in [Mode::Ask, Mode::Bypass] {
            assert_eq!(classify(&enter, mode), Verdict::Allow, "Enter submits the form, it types nothing");
        }
    }

    #[test]
    fn launch_policy() {
        let v = |name, program, args| launch_verdict(name, program, args, Mode::Ask);
        assert_eq!(v("Character Map", r"C:\Windows\System32\charmap.exe", ""), Verdict::Allow);
        assert_eq!(v("Paint", "Microsoft.Paint_8wekyb3d8bbwe!App", ""), Verdict::Allow);
        assert!(asks(&v("Command Prompt", r"C:\Windows\System32\cmd.exe", "")));
        assert!(asks(&v(
            "PowerShell",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            ""
        )));
        assert!(asks(&v("Terminal", "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", "")));
        assert!(asks(&v("Registry Editor", r"C:\Windows\regedit.exe", "")));
        assert!(asks(&v("Tool", r"C:\tools\tool.exe", "--run x")), "arguments ask");
        assert!(asks(&v("Setup", r"C:\dl\thing.msi", "")));
        assert!(asks(&v("Run me", r"C:\x\run.bat", "")));
        assert!(asks(&v("Python 3.12", r"C:\Python\python.exe", "")));
        assert!(asks(&v("Ubuntu", "CanonicalGroupLimited.Ubuntu_79rhkp1fndgsc!ubuntu", "")));
        assert_eq!(launch_verdict("PowerShell", "powershell.exe", "", Mode::Bypass), Verdict::Allow);
        assert!(asks(&launch_verdict("Character Map", "charmap.exe", "", Mode::Strict)));
    }

    fn press_probe<'a>(chord: &str, ct: i32, editable: bool, buttons: &'a [String], dialog: &'a [String]) -> Probe<'a> {
        let c = skyclimb_input::parse_chord(chord)
            .unwrap()
            .effective(&skyclimb_input::UsLayout)
            .unwrap();
        Probe {
            op: "press",
            ct,
            role: crate::outline::role(ct),
            editable,
            chord: c.consequence(),
            keys: Some(key_class(&c)),
            mods: c.has(skyclimb_input::Modifier::Ctrl) || c.has(skyclimb_input::Modifier::Alt) || c.has(skyclimb_input::Modifier::Win),
            buttons,
            dialog,
            context_known: true,
            form_known: true,
            ..Default::default()
        }
    }

    #[test]
    fn r6_1_paste_candidates_have_no_settings_word_or_search_exemption() {
        let default_paste = vec!["Paste (default)".to_string()];
        let plain_paste = vec!["Paste".to_string()];
        // A: a normal edit beside a default button named "Paste (default)".
        // B: an edit named Search in a non-dialog form beside a default "Paste" button.
        for (buttons, search, name) in [(&default_paste, false, "Message"), (&plain_paste, true, "Search")] {
            // Targeted Enter and Ctrl+Enter. A window-level Enter is classified on the focused
            // element with its fresh form (batch.rs, R5-11), which is this same probe.
            for chord in ["enter", "ctrl+enter"] {
                let mut p = press_probe(chord, EDIT, true, buttons, &[]);
                p.name = name;
                p.search = search;
                // "Always" asks; "Only the dangerous ones" asks when the request did not mention
                // pasting; bypass sends it.
                assert!(asks(&classify(&p, Mode::Strict)), "{chord} search={search}");
                p.paste_wanted = Some(false);
                assert!(asks(&classify(&p, Mode::Ask)), "{chord} search={search}");
                assert_eq!(classify(&p, Mode::Bypass), Verdict::Allow, "{chord} search={search}");
            }
            // A typed newline.
            let typed = Probe {
                op: "type",
                ct: EDIT,
                role: "edit",
                name,
                editable: true,
                search,
                newline: true,
                controls: false,
                context_known: true,
                form_known: true,
                buttons,
                paste_wanted: Some(false),
                ..Default::default()
            };
            assert!(asks(&classify(&typed, Mode::Strict)), "newline search={search}");
            assert!(asks(&classify(&typed, Mode::Ask)), "newline search={search}");
            assert_eq!(classify(&typed, Mode::Bypass), Verdict::Allow);
        }
        // The settings exemption still holds for a checkbox clicked directly.
        let check = Probe {
            op: "click",
            ct: CHECKBOX,
            role: "check box",
            name: "Paste options",
            context_known: true,
            ..Default::default()
        };
        assert!(!matches!(classify(&check, Mode::Ask), Verdict::Refuse(_)));
    }

    #[test]
    fn r5_3_enter_beside_a_paste_default_button_is_judged_as_a_paste() {
        // A dialog with an edit and a default Paste button: Enter in the edit, or a typed newline,
        // asks at "Always", asks at "Only the dangerous ones" when the request did not mention
        // pasting, and is sent in bypass. Never refused.
        let paste = vec!["Paste".to_string()];
        let texts = vec!["Clipboard".to_string(), "Paste".to_string()];
        let mut p = press_probe("enter", EDIT, true, &[], &texts);
        p.dialog_buttons = &paste;
        p.paste_wanted = Some(false);
        assert!(asks(&classify(&p, Mode::Strict)));
        assert!(asks(&classify(&p, Mode::Ask)));
        assert_eq!(classify(&p, Mode::Bypass), Verdict::Allow);
        // The user asked to paste: the dialog is a calm one, so Enter runs.
        p.paste_wanted = Some(true);
        assert_eq!(classify(&p, Mode::Ask), Verdict::Allow);
        let typed = Probe {
            op: "type",
            ct: EDIT,
            role: "edit",
            editable: true,
            newline: true,
            controls: true,
            context_known: true,
            dialog: &texts,
            dialog_buttons: &paste,
            paste_wanted: Some(false),
            ..Default::default()
        };
        // Strict mode refuses control characters in typed text on its own (send them as presses).
        assert!(matches!(classify(&typed, Mode::Strict), Verdict::Refuse(m) if m.contains("control characters")));
        assert!(asks(&classify(&typed, Mode::Ask)));
        assert_eq!(classify(&typed, Mode::Bypass), Verdict::Allow);
        // A form's default button too (not only dialogs), localized names included.
        for b in ["Paste", "Einfügen", "貼り付け"] {
            let buttons = vec![b.to_string()];
            let p = press_probe("enter", EDIT, true, &buttons, &[]);
            assert!(asks(&classify(&p, Mode::Strict)), "{b}");
            assert_eq!(classify(&p, Mode::Bypass), Verdict::Allow, "{b}");
        }
        // Shift+Enter and Ctrl+Enter can press it as well.
        for c in ["shift+enter", "ctrl+enter"] {
            let p = press_probe(c, EDIT, true, &paste, &[]);
            assert!(asks(&classify(&p, Mode::Strict)), "{c}");
            assert_eq!(classify(&p, Mode::Bypass), Verdict::Allow, "{c}");
        }
        // R6-1: a button candidate named "Paste options" is still a button Enter could press (the
        // settings exemption is for checkboxes, radio buttons and combo boxes clicked directly).
        // Other keys and Enter on the focused button itself (which presses that button) are
        // judged as before.
        let opts = vec!["Paste options".to_string()];
        let mut o = press_probe("enter", EDIT, true, &opts, &[]);
        o.paste_wanted = Some(false);
        assert!(asks(&classify(&o, Mode::Ask)));
        assert_eq!(classify(&press_probe("tab", EDIT, true, &paste, &[]), Mode::Ask), Verdict::Allow);
        let mut ok = press_probe("enter", BUTTON, false, &paste, &[]);
        ok.name = "OK";
        ok.actionable = true;
        ok.dialog_unknown = false;
        assert_eq!(classify(&ok, Mode::Ask), Verdict::Allow);
    }

    #[test]
    fn shortcuts_are_classified_by_the_keys_that_go_down() {
        // HN-2, R3-7: exactly the listed keys are free; save, menus and access keys, function keys,
        // printable keys outside a text field and unknown chords ask.
        let free = |c: &str, ct: i32, ed: bool| classify(&press_probe(c, ct, ed, &[], &[]), Mode::Ask) == Verdict::Allow;
        let asks_ = |c: &str, ct: i32, ed: bool| asks(&classify(&press_probe(c, ct, ed, &[], &[]), Mode::Ask));
        for c in [
            "left",
            "home",
            "end",
            "pageup",
            "tab",
            "shift+tab",
            "escape",
            "backspace",
            "ctrl+a",
            "ctrl+c",
            "ctrl+x",
            "ctrl+z",
            "ctrl+y",
            "ctrl+f",
        ] {
            assert!(free(c, EDIT, true), "{c} in a field");
        }
        assert!(free("x", EDIT, true), "a letter in a text field types");
        assert!(free("shift+a", DOCUMENT, true));
        for c in [
            "ctrl+s",
            "alt+f",
            "alt",
            "f10",
            "shift+f10",
            "apps",
            "ctrl+shift+s",
            "ctrl+p",
            "ctrl+n",
            "ctrl+?",
            "f5",
            "shift+down",
            "ctrl+shift+z",
            "ctrl+left",
            "ctrl+tab",
        ] {
            assert!(asks_(c, EDIT, true), "{c} asks");
        }
        // A printable key outside a text field can be an access key or a single-key command.
        assert!(asks_("d", 50008, false));
        assert!(asks_("shift+d", 50033, false));
        assert!(asks_("?", 50033, false), "? is shift+/ underneath");
        // Space on a button is a click on it; on a pane it asks; in a field it types.
        assert!(asks_("space", 50033, false));
        assert!(free("space", EDIT, true));
        // Bypass lets them through; password and paste rules do not change.
        assert_eq!(classify(&press_probe("alt+f", EDIT, true, &[], &[]), Mode::Bypass), Verdict::Allow);
    }

    #[test]
    fn typing_needs_a_text_field() {
        // CR-2: `type` into a button or list sends keys that press access keys and commands.
        let t = |ct: i32, ed: bool, mode: Mode| {
            classify(
                &Probe {
                    op: "type",
                    ct,
                    role: crate::outline::role(ct),
                    editable: ed,
                    ..Default::default()
                },
                mode,
            )
        };
        for mode in [Mode::Ask, Mode::Strict] {
            assert!(matches!(t(50000, false, mode), Verdict::Refuse(_)));
            assert!(matches!(t(50008, false, mode), Verdict::Refuse(_)));
        }
        assert_eq!(t(EDIT, true, Mode::Ask), Verdict::Allow);
        // Bypass types into whatever the model picked (a Word page that only has a Text pattern).
        assert_eq!(t(50000, false, Mode::Bypass), Verdict::Allow);
        assert_eq!(t(DOCUMENT, false, Mode::Bypass), Verdict::Allow);
        // R3-7: editable only on positive evidence.
        assert!(editable(COMBOBOX, true, Some(false), false, true));
        assert!(!editable(COMBOBOX, true, None, false, true), "IsReadOnly unknown");
        assert!(!editable(COMBOBOX, true, Some(true), false, true), "read-only");
        assert!(!editable(COMBOBOX, false, None, false, true));
        assert!(!editable(DOCUMENT, false, None, true, true), "a document with only a Text pattern");
        assert!(editable(DOCUMENT, true, Some(false), true, true));
        assert!(
            editable(EDIT, false, None, true, true),
            "an edit with a Text pattern that takes focus"
        );
        assert!(!editable(EDIT, false, None, true, false), "not focusable");
        assert!(!editable(EDIT, true, Some(true), true, true), "a read-only edit");
    }

    #[test]
    fn r3_7_only_the_listed_keys_are_free() {
        let class = |s: &str| key_class(&skyclimb_input::parse_chord(s).unwrap());
        for k in [
            "left",
            "right",
            "up",
            "down",
            "home",
            "end",
            "pageup",
            "pagedown",
            "tab",
            "shift+tab",
            "escape",
            "ctrl+a",
            "ctrl+c",
            "ctrl+x",
            "ctrl+z",
            "ctrl+y",
            "ctrl+f",
        ] {
            assert_eq!(class(k), KeyClass::Free, "{k}");
        }
        for k in [
            "f1",
            "f5",
            "f12",
            "ctrl+left",
            "ctrl+shift+z",
            "ctrl+tab",
            "ctrl+plus",
            "insert",
            "shift+left",
            "ctrl+backspace",
        ] {
            assert_eq!(class(k), KeyClass::Unknown, "{k} is not free");
        }
        assert_eq!(class("backspace"), KeyClass::Erase);
        assert_eq!(class("delete"), KeyClass::Erase);
        assert_eq!(class("enter"), KeyClass::Enter);
        assert_eq!(class("f10"), KeyClass::Menu);
        // Function keys ask anywhere; backspace asks outside a text field.
        assert!(asks(&classify(&press_probe("f5", EDIT, true, &[], &[]), Mode::Ask)));
        assert!(asks(&classify(&press_probe("backspace", 50008, false, &[], &[]), Mode::Ask)));
        assert_eq!(classify(&press_probe("backspace", EDIT, true, &[], &[]), Mode::Ask), Verdict::Allow);
        // Strict mode: a printable key is typing.
        assert!(asks(&classify(&press_probe("a", EDIT, true, &[], &[]), Mode::Strict)));
        assert_eq!(classify(&press_probe("a", EDIT, true, &[], &[]), Mode::Ask), Verdict::Allow);
        // Modifier and menu chords are classified before the activation branch.
        assert!(asks(&classify(&press_probe("alt+enter", 50000, false, &[], &[]), Mode::Ask)));
        assert!(asks(&classify(&press_probe("ctrl+space", 50000, false, &[], &[]), Mode::Ask)));
    }

    #[test]
    fn v7_double_click_on_an_item_is_an_open() {
        let p = |op: &'static str, ct: i32, name: &'static str| Probe {
            op,
            ct,
            role: crate::outline::role(ct),
            name,
            context_known: true,
            ..Default::default()
        };
        for ct in [LISTITEM, TREEITEM, DATAITEM] {
            for name in ["report.pdf", "Notes.lnk", "Recycle Bin", ""] {
                assert!(asks(&classify(&p("open", ct, name), Mode::Ask)), "{ct} {name:?}");
                assert!(asks(&classify(&p("open", ct, name), Mode::Strict)), "{ct} {name:?}");
            }
            // A single click only selects such an item.
            assert_eq!(classify(&p("click", ct, "report.pdf"), Mode::Ask), Verdict::Allow);
        }
        // Elsewhere a double click is judged as a click.
        assert_eq!(classify(&p("open", BUTTON, "Bold"), Mode::Ask), Verdict::Allow);
        assert!(asks(&classify(&p("open", BUTTON, "Delete"), Mode::Ask)));
        assert_eq!(classify(&p("open", LISTITEM, "report.pdf"), Mode::Bypass), Verdict::Allow);
    }

    #[test]
    fn r3_8_navigation_exemption_needs_select_or_expand() {
        let p = |op: &'static str, ct: i32| Probe {
            op,
            ct,
            role: crate::outline::role(ct),
            name: "Delete account",
            context_known: true,
            ..Default::default()
        };
        assert!(
            asks(&classify(&p("click", LISTITEM), Mode::Ask)),
            "Invoke on a list item named Delete account"
        );
        assert_eq!(classify(&p("select", LISTITEM), Mode::Ask), Verdict::Allow);
        assert!(asks(&classify(&p("click", TABITEM), Mode::Ask)));
        // Search fields by whole word only.
        assert!(search_field("Search", ""));
        assert!(search_field("", "searchBox"));
        assert!(search_field("", "filter_text"));
        assert!(!search_field("Research notes", ""));
        assert!(!search_field("Findings", "researchNotes"));
        // The paste-settings exemption covers only checkboxes, radio buttons and combo boxes.
        let paste = |ct: i32, mode: Mode| {
            classify(
                &Probe {
                    op: "click",
                    ct,
                    name: "Paste options",
                    context_known: true,
                    ..Default::default()
                },
                mode,
            )
        };
        assert!(asks(&paste(50000, Mode::Strict)), "a button named Paste options pastes");
        assert_eq!(paste(50000, Mode::Bypass), Verdict::Allow);
        for ct in [CHECKBOX, RADIO, COMBOBOX] {
            assert_eq!(paste(ct, Mode::Strict), Verdict::Allow);
        }
    }

    #[test]
    fn r3_19_strict_mode_refuses_control_characters_in_typed_text() {
        let p = Probe {
            op: "type",
            ct: EDIT,
            editable: true,
            controls: true,
            context_known: true,
            ..Default::default()
        };
        assert!(matches!(classify(&p, Mode::Strict), Verdict::Refuse(m) if m.contains("split") || m.contains("own press")));
        assert!(!matches!(classify(&p, Mode::Ask), Verdict::Refuse(_)));
    }

    #[test]
    fn r3_5_unread_form_context_asks_before_a_submission() {
        let mut p = press_probe("enter", EDIT, true, &[], &[]);
        p.context_known = false;
        assert!(matches!(classify(&p, Mode::Ask), Verdict::Ask(m) if m.contains("could not be read")));
        p.context_known = true;
        assert_eq!(classify(&p, Mode::Ask), Verdict::Allow);
    }

    #[test]
    fn ordinary_actions_run_without_a_question() {
        // MN-4 regression set: everyday steps that must not ask.
        let ok = |p: Probe| assert_eq!(classify(&p, Mode::Ask), Verdict::Allow, "{p:?}");
        for (ct, name) in [
            (LISTITEM, "Payment history"),
            (LISTITEM, "Delete old backups (folder)"),
            (TABITEM, "Payments"),
            (TREEITEM, "Sent items"),
            (TREEITEM, "Deleted items"),
            (HYPERLINK, "Payment history"),
            (HYPERLINK, "Purchases"),
            (HYPERLINK, "Sent"),
            (COMBOBOX, "Send as"),
            (50002, "Paste options"),
            (50000, "Shared with me"),
            (50000, "Open dialog"),
        ] {
            // R3-8: list, tab and tree items and combo boxes are exempt by name only when the step
            // selects or expands them.
            let navigates = matches!(ct, LISTITEM | TABITEM | TREEITEM | COMBOBOX);
            ok(Probe {
                op: if navigates { "select" } else { "click" },
                ct,
                role: crate::outline::role(ct),
                name,
                ..Default::default()
            });
        }
        // Enter in a search field beside Send; Enter in a field whose own form has only OK.
        let send: Vec<String> = vec!["Send".into()];
        ok(Probe {
            search: true,
            ..press_probe("enter", EDIT, true, &send, &[])
        });
        let calm: Vec<String> = vec!["OK".into(), "Cancel".into()];
        ok(press_probe("enter", EDIT, true, &calm, &[]));
        ok(press_probe("ctrl+a", EDIT, true, &send, &[]));
        // And their adversarial twins still ask.
        let ask = |p: Probe| assert!(asks(&classify(&p, Mode::Ask)), "{p:?}");
        ask(press_probe("enter", EDIT, true, &send, &[]));
        ask(Probe {
            op: "click",
            ct: HYPERLINK,
            role: "link",
            name: "Delete account",
            ..Default::default()
        });
        ask(Probe {
            op: "click",
            ct: 50000,
            role: "button",
            name: "Payment history",
            ..Default::default()
        });
        let d: Vec<String> = vec!["Delete 3 files permanently?".into(), "Delete".into(), "Cancel".into()];
        ask(Probe {
            search: true,
            ..press_probe("enter", EDIT, true, &[], &d)
        });
        // A Paste menu item runs at this level unless the user's request is known not to mention
        // pasting; it is never refused.
        let paste = Probe {
            op: "click",
            ct: 50011,
            role: "menu item",
            name: "Paste",
            ..Default::default()
        };
        assert_eq!(classify(&paste, Mode::Ask), Verdict::Allow);
        ask(Probe {
            paste_wanted: Some(false),
            ..paste
        });
    }

    #[test]
    fn only_ordinary_gui_apps_launch_without_a_question() {
        // HN-9: the program a launch runs must be an installed GUI app; anything else asks.
        let mut pe = vec![0u8; 512];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x80 + 24 + 68..0x80 + 24 + 70].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(pe_subsystem(&pe), Some(2));
        pe[0x80 + 24 + 68] = 3;
        assert_eq!(pe_subsystem(&pe), Some(3));
        assert_eq!(pe_subsystem(b"not a program"), None);
        assert!(ordinary_app("Microsoft.Paint_8wekyb3d8bbwe!App").is_ok());
        assert!(ordinary_app("ms-settings:display").is_ok());
        // Outside the install folders: this test binary itself.
        let me = std::env::current_exe().unwrap();
        assert!(ordinary_app(&me.to_string_lossy()).is_err());
        assert!(ordinary_app(r"C:\Users\x\Downloads\tool.exe").is_err());
        assert!(ordinary_app(r"C:\Program Files\..\Users\x\tool.exe").is_err());
        assert!(ordinary_app(r"C:\Program Files\x\run.bat").is_err());
        if let Ok(root) = std::env::var("SystemRoot") {
            let charmap = format!("{root}\\System32\\charmap.exe");
            if std::path::Path::new(&charmap).exists() {
                assert!(ordinary_app(&charmap).is_ok(), "a GUI program in Windows");
            }
            let cmd = format!("{root}\\System32\\cmd.exe");
            if std::path::Path::new(&cmd).exists() {
                assert!(ordinary_app(&cmd).is_err(), "a console program asks");
            }
        }
    }

    #[test]
    fn nonces_come_from_the_system_generator() {
        let a: Vec<u64> = (0..64).map(|_| nonce()).collect();
        let distinct: std::collections::HashSet<u64> = a.iter().copied().collect();
        assert_eq!(distinct.len(), a.len());
        assert!(a.iter().all(|x| *x != 0));
        // Not a counter: neighbouring values differ in many bits.
        assert!(a.windows(2).all(|w| (w[0] ^ w[1]).count_ones() > 8));
    }

    #[test]
    fn the_approval_log_keeps_names_only_when_asked() {
        // MN-5
        let r = bypass_request("invoke", "button", "Pay sentinel-7731");
        let plain = log_line(&r, "approved", "voice", false).to_string();
        assert!(plain.contains("\"op\":\"invoke\"") && plain.contains("\"role\":\"button\""));
        assert!(!plain.contains("sentinel"));
        assert!(log_line(&r, "approved", "voice", true).to_string().contains("sentinel-7731"));
    }

    #[test]
    fn approvals_expire_need_the_nonce_and_end_on_stop() {
        let mut s = Store::default();
        let (id, nonce) = s.open_full(binding("click", None), "x".into(), "button", "Send");
        assert!(s.decide_with(id, nonce ^ 1, true, "pipe").is_err(), "wrong nonce");
        assert_eq!(s.get(id).map(|r| r.state), Some(State::Waiting));
        // Expired: neither answerable nor usable.
        s.reqs.last_mut().unwrap().asked = Instant::now() - EXPIRY - Duration::from_secs(1);
        assert!(s.decide_with(id, nonce, true, "pipe").is_err());
        assert_eq!(s.waiting(), None);
        let (id, nonce) = s.open_full(binding("click", None), "x".into(), "button", "Send");
        s.decide_with(id, nonce, true, "pipe").unwrap();
        s.reqs.last_mut().unwrap().asked = Instant::now() - EXPIRY - Duration::from_secs(1);
        assert!(matches!(s.check(id, &binding("click", None), true), Check::NotApproved(m) if m.contains("expired")));
        // A stop revokes waiting and approved requests.
        let (a, an) = s.open_full(binding("click", None), "x".into(), "button", "Send");
        s.decide_with(a, an, true, "pipe").unwrap();
        let b = s.open(binding("click", None), "y".into(), "button", "Send");
        assert_eq!(s.revoke_all("stop"), vec![a, b]);
        assert!(matches!(s.check(a, &binding("click", None), true), Check::NotApproved(_)));
        // A stop in between also changes the binding (generation), so an old approval cannot match.
        let mut later = binding("click", None);
        later.generation = 1;
        let (c, cn) = s.open_full(binding("click", None), "z".into(), "button", "Send");
        s.decide_with(c, cn, true, "pipe").unwrap();
        assert_eq!(s.check(c, &later, true), Check::Void);
        // So does a different name, role, drop target or dialog.
        let (d, dn) = s.open_full(binding("click", None), "z".into(), "button", "Send");
        s.decide_with(d, dn, true, "pipe").unwrap();
        let mut renamed = binding("click", None);
        renamed.detail = detail_hash("Delete all", 50000, None, None, &[]);
        assert_eq!(s.check(d, &renamed, true), Check::Void);
    }

    fn enter_on(ct: i32, name: &str, buttons: &[String], actionable: bool) -> Verdict {
        classify(
            &Probe {
                op: "press",
                role: crate::outline::role(ct),
                ct,
                name,
                chord: Some(Consequence::MaySubmit),
                keys: Some(KeyClass::Enter),
                buttons,
                context_known: true,
                actionable,
                ..Default::default()
            },
            Mode::Ask,
        )
    }

    #[test]
    fn r4_3_enter_is_both_activation_and_submission() {
        // An invokable data item named Delete: Enter on it is a click on Delete.
        assert!(asks(&enter_on(DATAITEM, "Delete", &[], true)));
        assert!(asks(&enter_on(DATAITEM, "Delete", &[], false)), "data items activate by role too");
        // A custom control with an Invoke pattern activates whatever its role.
        assert!(asks(&enter_on(50025, "Delete", &[], true)));
        assert_eq!(
            enter_on(50025, "Delete", &[], false),
            Verdict::Allow,
            "no pattern, no role: not an activation"
        );
        // Enter on a harmless button in a form whose default button sends: the stricter holds.
        let form = vec!["Cancel".to_string(), "Send".to_string()];
        assert!(asks(&enter_on(BUTTON, "Cancel", &form, true)));
        assert_eq!(enter_on(BUTTON, "Cancel", &[], true), Verdict::Allow);
    }

    #[test]
    fn r4_6_unreadable_controls_ask_before_activation() {
        let mut p = probe_click("Dup", &[]);
        assert_eq!(classify(&p, Mode::Ask), Verdict::Allow);
        p.props_unknown = true;
        assert!(asks(&classify(&p, Mode::Ask)));
        // El::of marks a node with a failed read.
        let n = crate::sys::uia::Node {
            control_type: BUTTON,
            name: "Dup".into(),
            runtime_id: vec![1],
            caps_ok: true,
            props_failed: true,
            ..Default::default()
        };
        assert!(El::of(&n).props_unknown);
        let n = crate::sys::uia::Node {
            props_failed: false,
            caps_ok: false,
            ..n
        };
        assert!(El::of(&n).props_unknown);
    }

    #[test]
    fn r4_7_affirmative_clicks_need_their_dialog_read_now() {
        let mut p = probe_click("OK", &[]);
        assert_eq!(classify(&p, Mode::Ask), Verdict::Allow);
        p.dialog_unknown = true;
        assert!(asks(&classify(&p, Mode::Ask)));
        let mut p = probe_click("", &[]);
        p.dialog_unknown = true;
        assert!(asks(&classify(&p, Mode::Ask)), "an unnamed button too");
        let mut p = probe_click("Dup", &[]);
        p.dialog_unknown = true;
        assert_eq!(
            classify(&p, Mode::Ask),
            Verdict::Allow,
            "a plain name does not depend on the dialog"
        );
        // The gate passes it on: with no fresh dialog read, OK asks.
        let g = Gate {
            dialog_fresh: false,
            ..test_gate("click")
        };
        assert!(matches!(
            gated(
                &g.check_el(&el(BUTTON, "OK", Some((vec![4, 5], BUTTON))), "click", false)
                    .unwrap_err()
            ),
            Some(Gated::Ask(_))
        ));
    }

    #[test]
    fn r4_16_strict_mode_checks_keys_before_activation() {
        let space = |mode| {
            classify(
                &Probe {
                    op: "press",
                    role: "button",
                    ct: BUTTON,
                    name: "Dup",
                    chord: Some(Consequence::Activates),
                    keys: Some(KeyClass::Printable),
                    context_known: true,
                    ..Default::default()
                },
                mode,
            )
        };
        assert_eq!(space(Mode::Ask), Verdict::Allow);
        assert!(asks(&space(Mode::Strict)), "space is a printable key in strict mode");
    }

    #[test]
    fn r4_7_an_approval_needs_a_known_selection_read_at_its_use() {
        let key = Some((vec![4, 5], BUTTON));
        let g = test_gate("click");
        let _ = g.check_el(&el(BUTTON, "Send", key.clone()), "click", true);
        let id = approve_pending(&g);
        // Unknown selection: refused, never asked again (no approval loop).
        let unknown = Gate {
            presented: Some(id),
            selection_known: false,
            ..g.clone()
        };
        assert!(matches!(
            gated(&unknown.check_el(&el(BUTTON, "Send", key.clone()), "click", true).unwrap_err()),
            Some(Gated::Refuse(_))
        ));
        // The selection changed between the question and the consuming check: void.
        let moved = Gate {
            presented: Some(id),
            reselect: Some(Arc::new(|| Ok(12345))),
            ..g.clone()
        };
        assert_eq!(
            moved.check_el(&el(BUTTON, "Send", key.clone()), "click", false),
            Ok(()),
            "a look is not a use"
        );
        assert!(matches!(
            gated(&moved.check_el(&el(BUTTON, "Send", key.clone()), "click", true).unwrap_err()),
            Some(Gated::Void(_))
        ));
        // A selection that cannot be read at the use refuses.
        let _ = g.check_el(&el(BUTTON, "Send", key.clone()), "click", true);
        let id = approve_pending(&g);
        let failed = Gate {
            presented: Some(id),
            reselect: Some(Arc::new(|| Err("no".into()))),
            ..g.clone()
        };
        assert!(matches!(
            gated(&failed.check_el(&el(BUTTON, "Send", key.clone()), "click", true).unwrap_err()),
            Some(Gated::Refuse(_))
        ));
        // Same selection at the use: granted.
        let same = Gate {
            presented: Some(id),
            reselect: Some(Arc::new(|| Ok(0))),
            ..g.clone()
        };
        assert_eq!(same.check_el(&el(BUTTON, "Send", key), "click", true), Ok(()));
    }

    #[test]
    fn r4_2_form_buttons_have_no_cap() {
        let mut f = Forms::default();
        f.lines.push((None, None));
        for i in 0..200 {
            f.lines.push((Some(0), Some(format!("Item {i}"))));
        }
        f.lines.push((Some(0), Some("Send".into())));
        f.index.insert((vec![1], EDIT), 1);
        assert!(f.buttons_for(Some(&(vec![1], EDIT))).iter().any(|b| b == "Send"));
        assert!(f.buttons_for(None).iter().any(|b| b == "Send"));
    }
}
