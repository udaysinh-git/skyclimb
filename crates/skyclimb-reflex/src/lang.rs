//! The rule language: lexer, syntax tree and parser.
//!
//! A program is a few statements separated by newlines or `;`:
//!
//! ```text
//! program NAME [for DUR] [tick HZ] [rate N] [quiet DUR] [in X,Y,W,H]
//! let NAME = EXPR                 sensed again every tick
//! var NAME = EXPR                 set once at arm, changed with `set`
//! when COND do ACTIONS [MODS]     fires while COND holds (cooldown applies)
//! on COND do ACTIONS [MODS]       fires when COND turns true
//! every DUR do ACTIONS [MODS]     a timer
//! after DUR do ACTIONS            once, after DUR
//! ```
//!
//! MODS: `every DUR` or `cooldown DUR` (least time between fires), `once`, `until COND`,
//! `for DUR` (rule lifetime), `max N [times]`, `after DUR` (start later), `now` (a timer fires at
//! arm too). ACTIONS are separated by `,` or `then`.

use crate::value::Rect;
use std::fmt;

/// An element the rule names.
#[derive(Clone, Debug, PartialEq)]
pub enum ElemRef {
    /// `e12`: the engine's ref in the armed window.
    Ref(u64),
    /// `button "OK"`, or `"OK"` (any role): name contains the text, any case.
    Named { role: Option<String>, name: String },
    /// `focused`: the element with keyboard focus.
    Focused,
}

impl fmt::Display for ElemRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ElemRef::Ref(r) => write!(f, "e{r}"),
            ElemRef::Named { role: Some(r), name } => write!(f, "{r} \"{name}\""),
            ElemRef::Named { role: None, name } => write!(f, "\"{name}\""),
            ElemRef::Focused => write!(f, "focused"),
        }
    }
}

/// A region in the model's coordinates, or the whole scope.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Region {
    Rect(Rect),
    All,
}

/// Which blob a `blob(...)` returns when several match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    Largest,
    Leftmost,
    Rightmost,
    Top,
    Bottom,
    /// Nearest the pointer.
    Nearest,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Sensor {
    /// Text of an element (name, or value for fields), or text read in a region.
    Text(ElemTarget),
    Value(ElemRef),
    Exists(ElemRef),
    Enabled(ElemRef),
    Checked(ElemRef),
    Focused(ElemRef),
    /// A window or dialog whose title contains this text (in the armed window's app).
    Dialog(String),
    /// Pixels of one colour (within `tol` per channel) in a region, joined into blobs.
    Blob {
        color: u32,
        tol: u32,
        region: Region,
        min: u32,
        pick: Pick,
        site: usize,
    },
    /// The first element or blob whose centre is in the region (anything that appeared there).
    Thing {
        region: Region,
        site: usize,
    },
    /// Share of pixels in the region that differ from when the program was armed (0 to 1).
    Diff(Region),
    /// A key the user holds down right now.
    Key(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ElemTarget {
    Elem(ElemRef),
    Region(Region),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    /// Seconds since the program was armed.
    T,
    /// "HH:MM", local time.
    Clock,
    Hour,
    Minute,
    Second,
    /// The pointer as a thing.
    Pointer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Func {
    Has,
    Count,
    Index,
    Len,
    Abs,
    Min,
    Max,
    Dist,
    Num,
    Round,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
    Contains,
    Matches,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    X,
    Y,
    Left,
    Right,
    Top,
    Bottom,
    W,
    H,
    Vx,
    Vy,
    Text,
    Value,
    Enabled,
    Checked,
    Focused,
    Count,
}

const FIELDS: &[(&str, Field)] = &[
    ("x", Field::X),
    ("y", Field::Y),
    ("cx", Field::X),
    ("cy", Field::Y),
    ("left", Field::Left),
    ("right", Field::Right),
    ("top", Field::Top),
    ("bottom", Field::Bottom),
    ("w", Field::W),
    ("width", Field::W),
    ("h", Field::H),
    ("height", Field::H),
    ("vx", Field::Vx),
    ("vy", Field::Vy),
    ("text", Field::Text),
    ("value", Field::Value),
    ("enabled", Field::Enabled),
    ("checked", Field::Checked),
    ("focused", Field::Focused),
    ("count", Field::Count),
];

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Lit(String),
    Expr(Expr),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    None,
    Num(f64),
    Str(String),
    Bool(bool),
    /// A `let` or `var` slot.
    Var(usize),
    Builtin(Builtin),
    Elem(ElemRef),
    Sensor(Sensor),
    Field(Box<Expr>, Field),
    Not(Box<Expr>),
    Neg(Box<Expr>),
    Bin(BinOp, Box<Expr>, Box<Expr>),
    Call(Func, Vec<Expr>),
    /// `inside(thing, region)`.
    Inside(Box<Expr>, Region),
    /// `changed(expr)`: differs from the last tick's value.
    Changed(usize, Box<Expr>),
    /// A string with `{expr}` parts.
    Interp(Vec<Part>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Btn {
    Left,
    Right,
    Middle,
}

/// Where a pointer action goes: a thing (or element), or x, y.
#[derive(Clone, Debug, PartialEq)]
pub enum Pos {
    At(Expr),
    Xy(Expr, Expr),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// A chord; with a field, focus must be on it (the engine focuses it first when it is not).
    Press {
        chord: String,
        field: Option<ElemRef>,
    },
    Down(String),
    Up(String),
    /// Held while the rule's condition holds (or for `for_ms`), then released.
    Hold {
        chord: String,
        for_ms: Option<u64>,
    },
    Type {
        text: Expr,
        field: Option<ElemRef>,
    },
    Click {
        pos: Pos,
        button: Btn,
        count: u32,
    },
    Move(Pos),
    Scroll {
        dx: i32,
        dy: i32,
        at: Option<Pos>,
    },
    Gesture {
        spec: String,
        at: Option<Pos>,
    },
    Caret {
        field: ElemRef,
        index: Expr,
        select: Expr,
    },
    /// Select and delete each occurrence (or the first) of `needle` in the field's value.
    Delete {
        needle: Expr,
        field: ElemRef,
        all: bool,
    },
    Wait(u64),
    Set(usize, Expr),
    Stop(Option<Expr>),
    Wake(Option<Expr>),
    Note(Expr),
}

impl Action {
    /// Sends input to the window (so it needs the window in front and pauses on user input).
    pub fn injects(&self) -> bool {
        !matches!(
            self,
            Action::Wait(_) | Action::Set(..) | Action::Stop(_) | Action::Wake(_) | Action::Note(_)
        )
    }

    /// Writes into a field (refused for password fields).
    pub fn writes_field(&self) -> Option<&ElemRef> {
        match self {
            Action::Type { field, .. } | Action::Press { field, .. } => field.as_ref(),
            Action::Caret { field, .. } | Action::Delete { field, .. } => Some(field),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Trigger {
    When(Expr),
    On(Expr),
    Every(u64),
    After(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub trigger: Trigger,
    pub actions: Vec<Action>,
    pub cooldown_ms: Option<u64>,
    pub until: Option<Expr>,
    pub for_ms: Option<u64>,
    pub max: Option<u32>,
    pub start_ms: u64,
    /// A timer also fires at arm.
    pub now: bool,
    /// The rule as written, for reports.
    pub src: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Header {
    pub name: Option<String>,
    pub life_ms: Option<u64>,
    pub tick_hz: Option<u32>,
    pub rate: Option<u32>,
    pub quiet_ms: Option<u64>,
    pub region: Option<Rect>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub name: String,
    pub expr: Expr,
    /// `var` (kept, changed by `set`) rather than `let` (sensed each tick).
    pub var: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub header: Header,
    pub slots: Vec<Slot>,
    pub rules: Vec<Rule>,
    /// Number of per-site memories (`changed`, blob tracking).
    pub sites: usize,
}

/// A parse error with where it happened.
#[derive(Clone, Debug, PartialEq)]
pub struct ParseError {
    /// 1-based statement number.
    pub stmt: usize,
    /// The text near the error.
    pub near: String,
    pub msg: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.near.is_empty() {
            write!(f, "statement {}: {}", self.stmt, self.msg)
        } else {
            write!(f, "statement {}, near \"{}\": {}", self.stmt, self.near, self.msg)
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Lexer

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    /// A number with a time unit, in ms.
    Dur(u64),
    Str(String),
    Color(u32, u32),
    Ref(u64),
    Ident(String),
    Sym(&'static str),
    Sep,
}

#[derive(Clone, Debug)]
struct Lexed {
    tok: Tok,
    /// Byte offset in the statement source.
    at: usize,
}

const SYMS: &[&str] = &[
    "<=", ">=", "==", "!=", "&&", "||", "(", ")", ",", ".", "+", "-", "*", "/", "<", ">", "=", "!", "{", "}",
];

fn unit_ms(u: &str) -> Option<f64> {
    Some(match u {
        "ms" => 1.0,
        "s" | "sec" | "secs" | "second" | "seconds" => 1000.0,
        "m" | "min" | "mins" | "minute" | "minutes" => 60_000.0,
        "h" | "hour" | "hours" => 3_600_000.0,
        _ => return None,
    })
}

fn lex(src: &str) -> Result<Vec<Lexed>, (usize, String)> {
    let b: Vec<char> = src.chars().collect();
    // Byte offsets of each char, for error snippets.
    let offs: Vec<usize> = src.char_indices().map(|(i, _)| i).chain(std::iter::once(src.len())).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let at = offs[i];
        if c == '\n' || c == ';' {
            out.push(Lexed { tok: Tok::Sep, at });
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '"' || c == '\'' {
            let q = c;
            let mut s = String::new();
            i += 1;
            loop {
                match b.get(i) {
                    None => return Err((at, "a string is not closed".into())),
                    Some(&ch) if ch == q => {
                        i += 1;
                        break;
                    }
                    Some('\\') => {
                        match b.get(i + 1) {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(&o) => s.push(o),
                            None => return Err((at, "a string is not closed".into())),
                        }
                        i += 2;
                    }
                    Some(&ch) => {
                        s.push(ch);
                        i += 1;
                    }
                }
            }
            out.push(Lexed { tok: Tok::Str(s), at });
        } else if c == '#' {
            let mut j = i + 1;
            while j < b.len() && b[j].is_ascii_hexdigit() {
                j += 1;
            }
            let hex: String = b[i + 1..j].iter().collect();
            let rgb = match hex.len() {
                6 => u32::from_str_radix(&hex, 16).map_err(|_| (at, format!("bad colour #{hex}")))?,
                3 => {
                    let v = u32::from_str_radix(&hex, 16).map_err(|_| (at, format!("bad colour #{hex}")))?;
                    let (r, g, bl) = ((v >> 8) & 0xF, (v >> 4) & 0xF, v & 0xF);
                    ((r * 17) << 16) | ((g * 17) << 8) | (bl * 17)
                }
                _ => return Err((at, format!("bad colour #{hex}: write #rrggbb or #rgb"))),
            };
            let mut tol = 24;
            if b.get(j) == Some(&'~') {
                let mut k = j + 1;
                while k < b.len() && b[k].is_ascii_digit() {
                    k += 1;
                }
                let t: String = b[j + 1..k].iter().collect();
                tol = t
                    .parse()
                    .map_err(|_| (at, "a colour tolerance is a whole number: #535353~30".to_string()))?;
                j = k;
            }
            out.push(Lexed {
                tok: Tok::Color(rgb, tol.min(255)),
                at,
            });
            i = j;
        } else if c.is_ascii_digit() || (c == '.' && b.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            let mut j = i;
            while j < b.len() && (b[j].is_ascii_digit() || b[j] == '.') {
                j += 1;
            }
            let n: f64 = b[i..j]
                .iter()
                .collect::<String>()
                .parse()
                .map_err(|_| (at, "bad number".to_string()))?;
            let mut k = j;
            while k < b.len() && b[k].is_ascii_alphabetic() {
                k += 1;
            }
            let unit: String = b[j..k].iter().collect::<String>().to_ascii_lowercase();
            let tok = if unit.is_empty() || unit == "px" || unit == "hz" {
                Tok::Num(n)
            } else if let Some(m) = unit_ms(&unit) {
                Tok::Dur((n * m).round() as u64)
            } else {
                return Err((at, format!("unknown unit \"{unit}\" (ms, s, m, h, px, hz)")));
            };
            out.push(Lexed { tok, at });
            i = k;
        } else if c.is_alphabetic() || c == '_' {
            let mut j = i;
            while j < b.len() && (b[j].is_alphanumeric() || b[j] == '_') {
                j += 1;
            }
            let w: String = b[i..j].iter().collect();
            let lw = w.to_ascii_lowercase();
            let tok = match lw.strip_prefix('e').and_then(|d| d.parse::<u64>().ok()) {
                Some(r) if lw.len() > 1 && lw[1..].chars().all(|c| c.is_ascii_digit()) => Tok::Ref(r),
                _ => Tok::Ident(lw),
            };
            out.push(Lexed { tok, at });
            i = j;
        } else {
            let rest: String = b[i..(i + 2).min(b.len())].iter().collect();
            let Some(s) = SYMS.iter().find(|s| rest.starts_with(**s)) else {
                return Err((at, format!("unexpected character '{c}'")));
            };
            out.push(Lexed { tok: Tok::Sym(s), at });
            i += s.chars().count();
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------------------------------------
// Parser

const ROLES: &[&str] = &[
    "button",
    "edit",
    "field",
    "text",
    "link",
    "hyperlink",
    "checkbox",
    "radio",
    "tab",
    "tabitem",
    "item",
    "listitem",
    "menuitem",
    "menu",
    "combobox",
    "image",
    "slider",
    "group",
    "pane",
    "document",
    "heading",
    "cell",
    "treeitem",
];

const ACTIONS: &[&str] = &[
    "press", "key", "down", "up", "release", "hold", "type", "click", "move", "scroll", "gesture", "caret", "delete", "wait", "set",
    "stop", "wake", "note",
];

const MODS: &[&str] = &["every", "cooldown", "once", "until", "for", "max", "after", "now"];

struct P<'a> {
    toks: Vec<Lexed>,
    i: usize,
    src: &'a str,
    stmt: usize,
    slots: &'a mut Vec<Slot>,
    sites: &'a mut usize,
}

type R<T> = Result<T, ParseError>;

impl P<'_> {
    fn err<T>(&self, msg: impl Into<String>) -> R<T> {
        let at = self.toks.get(self.i).map(|t| t.at).unwrap_or(self.src.len());
        let near: String = self.src[at.min(self.src.len())..].chars().take(24).collect();
        Err(ParseError {
            stmt: self.stmt,
            near: near.trim().to_string(),
            msg: msg.into(),
        })
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.i).map(|t| &t.tok)
    }

    fn peek2(&self) -> Option<&Tok> {
        self.toks.get(self.i + 1).map(|t| &t.tok)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.i).map(|t| t.tok.clone());
        self.i += 1;
        t
    }

    fn done(&self) -> bool {
        self.i >= self.toks.len()
    }

    fn is_word(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(s)) if s == w)
    }

    fn eat_word(&mut self, w: &str) -> bool {
        if self.is_word(w) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn is_sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Tok::Sym(x)) if *x == s)
    }

    fn eat_sym(&mut self, s: &str) -> bool {
        if self.is_sym(s) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect_sym(&mut self, s: &str, what: &str) -> R<()> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            self.err(format!("expected '{s}' {what}"))
        }
    }

    fn ident(&mut self, what: &str) -> R<String> {
        match self.next() {
            Some(Tok::Ident(s)) => Ok(s),
            _ => {
                self.i -= 1;
                self.err(format!("expected {what}"))
            }
        }
    }

    fn site(&mut self) -> usize {
        *self.sites += 1;
        *self.sites - 1
    }

    fn duration(&mut self, what: &str) -> R<u64> {
        match self.peek().cloned() {
            Some(Tok::Dur(ms)) => {
                self.i += 1;
                Ok(ms)
            }
            Some(Tok::Num(n)) => {
                if let Some(Tok::Ident(u)) = self.peek2().cloned()
                    && let Some(m) = unit_ms(&u)
                {
                    self.i += 2;
                    return Ok((n * m).round() as u64);
                }
                self.err(format!("{what} needs a unit: 200ms, 5s, 2m"))
            }
            _ => self.err(format!("expected a duration for {what} (200ms, 5s, 2m)")),
        }
    }

    fn number(&mut self, what: &str) -> R<f64> {
        let neg = self.eat_sym("-");
        match self.next() {
            Some(Tok::Num(n)) => Ok(if neg { -n } else { n }),
            _ => {
                self.i -= 1;
                self.err(format!("expected a number for {what}"))
            }
        }
    }

    /// `x,y,w,h` or `all`.
    fn region(&mut self) -> R<Region> {
        if self.eat_word("all") || self.eat_word("window") {
            return Ok(Region::All);
        }
        let mut v = [0i32; 4];
        for (k, slot) in v.iter_mut().enumerate() {
            if k > 0 {
                self.expect_sym(",", "between region numbers (x,y,w,h)")?;
            }
            *slot = self.number("a region (x,y,w,h)")?.round() as i32;
        }
        if v[2] <= 0 || v[3] <= 0 {
            return self.err("a region's width and height must be above 0 (x,y,w,h)");
        }
        Ok(Region::Rect(Rect::new(v[0], v[1], v[2], v[3])))
    }

    fn elem(&mut self) -> R<ElemRef> {
        match self.peek().cloned() {
            Some(Tok::Ref(r)) => {
                self.i += 1;
                Ok(ElemRef::Ref(r))
            }
            Some(Tok::Str(s)) => {
                self.i += 1;
                Ok(ElemRef::Named { role: None, name: s })
            }
            Some(Tok::Ident(w)) if w == "focused" => {
                self.i += 1;
                Ok(ElemRef::Focused)
            }
            Some(Tok::Ident(w)) if ROLES.contains(&w.as_str()) => {
                self.i += 1;
                match self.next() {
                    Some(Tok::Str(s)) => Ok(ElemRef::Named { role: Some(w), name: s }),
                    _ => {
                        self.i -= 1;
                        self.err(format!("after the role {w} write its name in quotes: {w} \"OK\""))
                    }
                }
            }
            _ => self.err("expected an element: eN, \"name\", role \"name\" (button \"OK\") or focused"),
        }
    }

    fn chord(&mut self) -> R<String> {
        let mut parts = Vec::new();
        loop {
            match self.next() {
                Some(Tok::Ident(w)) => parts.push(w),
                Some(Tok::Ref(r)) => parts.push(format!("e{r}")),
                Some(Tok::Num(n)) => parts.push(crate::value::num(n)),
                Some(Tok::Str(s)) if parts.is_empty() => return Ok(s),
                _ => {
                    self.i -= 1;
                    return self.err("expected a key: space, enter, ctrl+end, \"ctrl+shift+p\"");
                }
            }
            if !self.eat_sym("+") {
                break;
            }
        }
        Ok(parts.join("+"))
    }

    // Expressions, loosest first.
    fn expr(&mut self) -> R<Expr> {
        let mut l = self.and()?;
        while self.eat_word("or") || self.eat_sym("||") {
            let r = self.and()?;
            l = Expr::Bin(BinOp::Or, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn and(&mut self) -> R<Expr> {
        let mut l = self.not()?;
        while self.eat_word("and") || self.eat_sym("&&") {
            let r = self.not()?;
            l = Expr::Bin(BinOp::And, Box::new(l), Box::new(r));
        }
        Ok(l)
    }

    fn not(&mut self) -> R<Expr> {
        if self.eat_word("not") || self.eat_sym("!") {
            return Ok(Expr::Not(Box::new(self.not()?)));
        }
        self.cmp()
    }

    fn cmp(&mut self) -> R<Expr> {
        let l = self.add()?;
        let op = match self.peek() {
            Some(Tok::Sym("<")) => BinOp::Lt,
            Some(Tok::Sym("<=")) => BinOp::Le,
            Some(Tok::Sym(">")) => BinOp::Gt,
            Some(Tok::Sym(">=")) => BinOp::Ge,
            Some(Tok::Sym("==")) => BinOp::Eq,
            Some(Tok::Sym("=")) => BinOp::Eq,
            Some(Tok::Sym("!=")) => BinOp::Ne,
            Some(Tok::Ident(w)) if w == "contains" || w == "has" => BinOp::Contains,
            Some(Tok::Ident(w)) if w == "matches" => BinOp::Matches,
            Some(Tok::Ident(w)) if w == "is" => {
                self.i += 1;
                let neg = self.eat_word("not");
                let r = self.add()?;
                let e = Expr::Bin(BinOp::Eq, Box::new(l), Box::new(r));
                return Ok(if neg { Expr::Not(Box::new(e)) } else { e });
            }
            _ => return Ok(l),
        };
        self.i += 1;
        let r = self.add()?;
        Ok(Expr::Bin(op, Box::new(l), Box::new(r)))
    }

    fn add(&mut self) -> R<Expr> {
        let mut l = self.mul()?;
        loop {
            let op = if self.eat_sym("+") {
                BinOp::Add
            } else if self.eat_sym("-") {
                BinOp::Sub
            } else {
                return Ok(l);
            };
            let r = self.mul()?;
            l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
    }

    fn mul(&mut self) -> R<Expr> {
        let mut l = self.unary()?;
        loop {
            let op = if self.eat_sym("*") {
                BinOp::Mul
            } else if self.eat_sym("/") {
                BinOp::Div
            } else {
                return Ok(l);
            };
            let r = self.unary()?;
            l = Expr::Bin(op, Box::new(l), Box::new(r));
        }
    }

    fn unary(&mut self) -> R<Expr> {
        if self.eat_sym("-") {
            return Ok(Expr::Neg(Box::new(self.unary()?)));
        }
        let mut e = self.primary()?;
        while self.eat_sym(".") {
            let f = self.ident("a field after '.'")?;
            let Some((_, fld)) = FIELDS.iter().find(|(n, _)| *n == f) else {
                self.i -= 1;
                let names: Vec<&str> = FIELDS.iter().map(|(n, _)| *n).collect();
                return self.err(format!("unknown field .{f}; fields: {}", names.join(" ")));
            };
            e = Expr::Field(Box::new(e), *fld);
        }
        Ok(e)
    }

    fn primary(&mut self) -> R<Expr> {
        let Some(t) = self.next() else {
            return self.err("the statement ends where a value was expected");
        };
        match t {
            Tok::Num(n) => Ok(Expr::Num(n)),
            Tok::Dur(ms) => Ok(Expr::Num(ms as f64)),
            Tok::Str(s) => self.interp(&s),
            Tok::Ref(r) => Ok(Expr::Elem(ElemRef::Ref(r))),
            Tok::Color(..) => {
                self.i -= 1;
                self.err("a colour goes inside blob(...): blob(#535353~30 in 0,0,100,100)")
            }
            Tok::Sym("(") => {
                let e = self.expr()?;
                self.expect_sym(")", "to close '('")?;
                Ok(e)
            }
            Tok::Ident(w) => self.word(w),
            _ => {
                self.i -= 1;
                self.err("expected a value")
            }
        }
    }

    fn word(&mut self, w: String) -> R<Expr> {
        let simple = match w.as_str() {
            "true" | "yes" => Some(Expr::Bool(true)),
            "false" | "no" => Some(Expr::Bool(false)),
            "none" | "nothing" => Some(Expr::None),
            "t" | "elapsed" => Some(Expr::Builtin(Builtin::T)),
            "clock" => Some(Expr::Builtin(Builtin::Clock)),
            "hour" => Some(Expr::Builtin(Builtin::Hour)),
            "minute" => Some(Expr::Builtin(Builtin::Minute)),
            "second" => Some(Expr::Builtin(Builtin::Second)),
            "pointer" | "mouse" => Some(Expr::Builtin(Builtin::Pointer)),
            "focused" if !self.is_sym("(") => Some(Expr::Elem(ElemRef::Focused)),
            _ => None,
        };
        if let Some(e) = simple {
            return Ok(e);
        }
        if let Some(k) = self.slots.iter().position(|s| s.name == w) {
            return Ok(Expr::Var(k));
        }
        if ROLES.contains(&w.as_str())
            && let Some(Tok::Str(name)) = self.peek().cloned()
        {
            self.i += 1;
            return Ok(Expr::Elem(ElemRef::Named { role: Some(w), name }));
        }
        if !self.is_sym("(") {
            self.i -= 1;
            return self.err(format!(
                "unknown name \"{w}\": declare it with let or var first, or use a sensor such as blob(...), text(...), enabled(...)"
            ));
        }
        self.i += 1; // '('
        let e = match w.as_str() {
            "text" | "read" => {
                let target = if matches!(self.peek(), Some(Tok::Num(_)) | Some(Tok::Sym("-"))) || self.is_word("all") {
                    ElemTarget::Region(self.region()?)
                } else {
                    ElemTarget::Elem(self.elem()?)
                };
                Expr::Sensor(Sensor::Text(target))
            }
            "value" => Expr::Sensor(Sensor::Value(self.elem()?)),
            "exists" | "el" | "element" | "find" => {
                let e = self.elem()?;
                if w == "exists" {
                    Expr::Sensor(Sensor::Exists(e))
                } else {
                    Expr::Elem(e)
                }
            }
            "enabled" => Expr::Sensor(Sensor::Enabled(self.elem()?)),
            "checked" => Expr::Sensor(Sensor::Checked(self.elem()?)),
            "focused" => Expr::Sensor(Sensor::Focused(self.elem()?)),
            "dialog" | "window" => match self.next() {
                Some(Tok::Str(s)) => Expr::Sensor(Sensor::Dialog(s)),
                _ => {
                    self.i -= 1;
                    return self.err("dialog(\"title\"): the title text in quotes");
                }
            },
            "blob" | "color" | "colour" | "sprite" => self.blob()?,
            "thing" | "any" | "appeared" => {
                let region = self.region()?;
                let site = self.site();
                Expr::Sensor(Sensor::Thing { region, site })
            }
            "diff" | "change" => Expr::Sensor(Sensor::Diff(self.region()?)),
            "key" => {
                let k = self.chord()?;
                Expr::Sensor(Sensor::Key(k))
            }
            "changed" => {
                let inner = self.expr()?;
                let site = self.site();
                Expr::Changed(site, Box::new(inner))
            }
            "inside" | "within" => {
                let a = self.expr()?;
                self.expect_sym(",", "after the thing: inside(o, x,y,w,h)")?;
                let r = self.region()?;
                Expr::Inside(Box::new(a), r)
            }
            _ => {
                let (f, n) = match w.as_str() {
                    "has" | "contains" => (Func::Has, 2),
                    "count" => (Func::Count, 2),
                    "index" | "find_index" => (Func::Index, 2),
                    "len" | "length" => (Func::Len, 1),
                    "abs" => (Func::Abs, 1),
                    "min" => (Func::Min, 2),
                    "max" => (Func::Max, 2),
                    "dist" | "distance" => (Func::Dist, 2),
                    "num" | "number" => (Func::Num, 1),
                    "round" => (Func::Round, 1),
                    _ => {
                        self.i -= 2;
                        return self.err(format!(
                            "unknown function {w}(); sensors: text value exists enabled checked focused dialog blob thing diff key changed inside; functions: has count index len abs min max dist num round"
                        ));
                    }
                };
                let mut args = vec![self.expr()?];
                while self.eat_sym(",") {
                    args.push(self.expr()?);
                }
                if args.len() != n {
                    return self.err(format!("{w}() takes {n} value(s), got {}", args.len()));
                }
                Expr::Call(f, args)
            }
        };
        self.expect_sym(")", &format!("to close {w}("))?;
        Ok(e)
    }

    /// `blob(#rrggbb[~tol] [in REGION] [min N] [largest|leftmost|rightmost|top|bottom|nearest])`.
    fn blob(&mut self) -> R<Expr> {
        // `bg [TOL]`: anything that stands out from the region's own background (follows a page
        // that inverts, like a game's night mode).
        let (color, tol) = if self.eat_word("bg") || self.eat_word("background") {
            let tol = match self.peek() {
                Some(Tok::Num(_)) => self.number("tolerance")?.clamp(1.0, 255.0) as u32,
                _ => 40,
            };
            (crate::sense::BG, tol)
        } else {
            let Some(Tok::Color(color, tol)) = self.next() else {
                self.i -= 1;
                return self.err("blob(#rrggbb~tol in x,y,w,h) or blob(bg 40 in x,y,w,h): start with the colour");
            };
            (color, tol)
        };
        let (mut region, mut min, mut pick) = (Region::All, 4, Pick::Largest);
        loop {
            if self.eat_word("in") {
                region = self.region()?;
            } else if self.eat_word("min") {
                min = self.number("min pixels")?.max(1.0) as u32;
            } else if let Some(p) = [
                ("largest", Pick::Largest),
                ("biggest", Pick::Largest),
                ("leftmost", Pick::Leftmost),
                ("rightmost", Pick::Rightmost),
                ("top", Pick::Top),
                ("topmost", Pick::Top),
                ("bottom", Pick::Bottom),
                ("nearest", Pick::Nearest),
            ]
            .iter()
            .find(|(w, _)| self.is_word(w))
            {
                self.i += 1;
                pick = p.1;
            } else {
                break;
            }
        }
        let site = self.site();
        Ok(Expr::Sensor(Sensor::Blob {
            color,
            tol,
            region,
            min,
            pick,
            site,
        }))
    }

    /// A string; `{expr}` parts are evaluated when used, `{{` is a brace.
    fn interp(&mut self, s: &str) -> R<Expr> {
        if !s.contains('{') {
            return Ok(Expr::Str(s.to_string()));
        }
        let mut parts = Vec::new();
        let mut lit = String::new();
        let mut it = s.char_indices().peekable();
        while let Some((k, c)) = it.next() {
            if c == '{' {
                if it.peek().map(|x| x.1) == Some('{') {
                    it.next();
                    lit.push('{');
                    continue;
                }
                let Some(end) = s[k..].find('}') else {
                    return self.err("a '{' in the text is not closed (write {{ for a brace)");
                };
                let inner = &s[k + 1..k + end];
                if !lit.is_empty() {
                    parts.push(Part::Lit(std::mem::take(&mut lit)));
                }
                let toks = lex(inner).map_err(|(_, m)| ParseError {
                    stmt: self.stmt,
                    near: inner.to_string(),
                    msg: m,
                })?;
                let mut sub = P {
                    toks,
                    i: 0,
                    src: inner,
                    stmt: self.stmt,
                    slots: self.slots,
                    sites: self.sites,
                };
                let e = sub.expr()?;
                if !sub.done() {
                    return sub.err("extra words inside {...}");
                }
                parts.push(Part::Expr(e));
                while let Some((j, _)) = it.peek() {
                    if *j <= k + end {
                        it.next();
                    } else {
                        break;
                    }
                }
            } else if c == '}' && it.peek().map(|x| x.1) == Some('}') {
                it.next();
                lit.push('}');
            } else {
                lit.push(c);
            }
        }
        if !lit.is_empty() {
            parts.push(Part::Lit(lit));
        }
        Ok(Expr::Interp(parts))
    }

    fn at_action_word(&self, k: usize) -> bool {
        matches!(self.toks.get(k).map(|t| &t.tok), Some(Tok::Ident(w)) if ACTIONS.contains(&w.as_str()))
    }

    fn pos(&mut self) -> R<Pos> {
        if matches!(self.peek(), Some(Tok::Str(_))) {
            return Ok(Pos::At(Expr::Elem(self.elem()?)));
        }
        let a = self.add()?;
        if self.is_sym(",") && !self.at_action_word(self.i + 1) && !self.is_then(self.i + 1) {
            self.i += 1;
            let b = self.add()?;
            return Ok(Pos::Xy(a, b));
        }
        Ok(Pos::At(a))
    }

    fn is_then(&self, k: usize) -> bool {
        matches!(self.toks.get(k).map(|t| &t.tok), Some(Tok::Ident(w)) if w == "then")
    }

    fn action(&mut self) -> R<Action> {
        let w =
            self.ident("an action: press, down, up, hold, type, click, move, scroll, gesture, caret, delete, wait, set, stop, wake, note")?;
        Ok(match w.as_str() {
            "press" | "key" => {
                let chord = self.chord()?;
                let field = if self.eat_word("in") { Some(self.elem()?) } else { None };
                Action::Press { chord, field }
            }
            "down" => Action::Down(self.chord()?),
            "up" | "release" => Action::Up(self.chord()?),
            "hold" => {
                let chord = self.chord()?;
                let for_ms = if self.eat_word("for") {
                    Some(self.duration("hold ... for")?)
                } else {
                    None
                };
                Action::Hold { chord, for_ms }
            }
            "type" => {
                let text = self.add()?;
                let field = if self.eat_word("in") || self.eat_word("into") {
                    Some(self.elem()?)
                } else {
                    None
                };
                Action::Type { text, field }
            }
            "click" => {
                let (mut button, mut count) = (Btn::Left, 1);
                loop {
                    if self.eat_word("right") {
                        button = Btn::Right;
                    } else if self.eat_word("middle") {
                        button = Btn::Middle;
                    } else if self.eat_word("double") {
                        count = 2;
                    } else {
                        break;
                    }
                }
                self.eat_word("at");
                Action::Click {
                    pos: self.pos()?,
                    button,
                    count,
                }
            }
            "move" => {
                self.eat_word("to");
                Action::Move(self.pos()?)
            }
            "scroll" => {
                let dir = self.ident("a direction: up, down, left, right")?;
                let n = if matches!(self.peek(), Some(Tok::Num(_))) {
                    self.number("notches")? as i32
                } else {
                    3
                };
                let (dx, dy) = match dir.as_str() {
                    "up" => (0, n),
                    "down" => (0, -n),
                    "left" => (-n, 0),
                    "right" => (n, 0),
                    _ => {
                        self.i -= 1;
                        return self.err("scroll up|down|left|right [N] [at POS]");
                    }
                };
                let at = if self.eat_word("at") { Some(self.pos()?) } else { None };
                Action::Scroll { dx, dy, at }
            }
            "gesture" | "draw" => {
                let Some(Tok::Str(spec)) = self.next() else {
                    self.i -= 1;
                    return self.err("gesture \"circle r100\" [at POS]: the gesture text in quotes");
                };
                skyclimb_input::gesture::parse(&spec, Some(skyclimb_input::Pt::new(0.0, 0.0))).map_err(|e| ParseError {
                    stmt: self.stmt,
                    near: spec.clone(),
                    msg: e,
                })?;
                let at = if self.eat_word("at") { Some(self.pos()?) } else { None };
                Action::Gesture { spec, at }
            }
            "caret" => {
                let field = self.elem()?;
                self.eat_word("at");
                let index = self.add()?;
                let select = if self.eat_word("select") { self.add()? } else { Expr::Num(0.0) };
                Action::Caret { field, index, select }
            }
            "delete" | "erase" => {
                let all = self.eat_word("all") || self.eat_word("every");
                let needle = self.add()?;
                if !(self.eat_word("in") || self.eat_word("from")) {
                    return self.err("delete \"text\" in eN: name the field");
                }
                let field = self.elem()?;
                let all = all || self.eat_word("all");
                Action::Delete { needle, field, all }
            }
            "wait" => Action::Wait(self.duration("wait")?),
            "set" => {
                let name = self.ident("a variable name after set")?;
                let Some(k) = self.slots.iter().position(|s| s.name == name) else {
                    self.i -= 1;
                    return self.err(format!("set {name}: declare it first with var {name} = ..."));
                };
                if !self.slots[k].var {
                    self.i -= 1;
                    return self.err(format!("{name} is a let (sensed each tick); only a var can be set"));
                }
                if !(self.eat_sym("=") || self.eat_word("to")) {
                    return self.err(format!("set {name} = VALUE"));
                }
                Action::Set(k, self.expr()?)
            }
            "stop" | "done" | "end" => Action::Stop(self.opt_text()?),
            "wake" | "tell" | "report" => Action::Wake(self.opt_text()?),
            "note" | "log" => match self.opt_text()? {
                Some(e) => Action::Note(e),
                None => return self.err("note \"text\""),
            },
            _ => {
                self.i -= 1;
                return self.err(format!(
                    "unknown action \"{w}\"; actions: press down up hold type click move scroll gesture caret delete wait set stop wake note"
                ));
            }
        })
    }

    fn opt_text(&mut self) -> R<Option<Expr>> {
        match self.peek() {
            Some(Tok::Str(_)) => Ok(Some(self.primary()?)),
            _ => Ok(None),
        }
    }

    fn actions(&mut self) -> R<Vec<Action>> {
        let mut v = vec![self.action()?];
        while self.eat_sym(",") || self.eat_word("then") || self.eat_word("and") {
            v.push(self.action()?);
        }
        Ok(v)
    }

    fn mods(&mut self, r: &mut Rule) -> R<()> {
        while !self.done() {
            let Some(Tok::Ident(w)) = self.peek().cloned() else {
                return self.err("unexpected text after the actions");
            };
            self.i += 1;
            match w.as_str() {
                "every" | "cooldown" => r.cooldown_ms = Some(self.duration(&w)?),
                "once" => r.max = Some(1),
                "until" => r.until = Some(self.expr()?),
                "for" => r.for_ms = Some(self.duration("for")?),
                "max" => {
                    r.max = Some(self.number("max")?.max(1.0) as u32);
                    self.eat_word("times");
                }
                "after" => r.start_ms = self.duration("after")?,
                "now" => r.now = true,
                _ => {
                    self.i -= 1;
                    return self.err(format!(
                        "unknown word \"{w}\"; after the actions write {} (separate actions with ',' or then)",
                        MODS.join(", ")
                    ));
                }
            }
        }
        Ok(())
    }

    fn header(&mut self, h: &mut Header) -> R<()> {
        while !self.done() {
            match self.next() {
                Some(Tok::Ident(w)) => match w.as_str() {
                    "name" => h.name = Some(self.name()?),
                    "for" | "life" => h.life_ms = Some(self.duration("for")?),
                    "tick" => h.tick_hz = Some(self.number("tick (per second)")?.round().max(1.0) as u32),
                    "rate" => {
                        h.rate = Some(self.number("rate (actions per second)")?.round().max(1.0) as u32);
                        if self.eat_sym("/") {
                            self.ident("s after rate N/")?;
                        }
                    }
                    "quiet" => h.quiet_ms = Some(self.duration("quiet")?),
                    "in" | "region" => match self.region()? {
                        Region::Rect(r) => h.region = Some(r),
                        Region::All => h.region = None,
                    },
                    other if h.name.is_none() => h.name = Some(other.to_string()),
                    other => {
                        self.i -= 1;
                        return self.err(format!("unknown program option \"{other}\" (name, for, tick, rate, quiet, in)"));
                    }
                },
                Some(Tok::Str(s)) if h.name.is_none() => h.name = Some(s),
                _ => {
                    self.i -= 1;
                    return self.err("program [NAME] [for DUR] [tick HZ] [rate N] [quiet DUR] [in x,y,w,h]");
                }
            }
        }
        Ok(())
    }

    fn name(&mut self) -> R<String> {
        match self.next() {
            Some(Tok::Ident(s)) | Some(Tok::Str(s)) => Ok(s),
            _ => {
                self.i -= 1;
                self.err("expected a name")
            }
        }
    }
}

/// Parses a whole program.
pub fn parse(src: &str) -> Result<Program, ParseError> {
    let mut header = Header::default();
    let mut slots: Vec<Slot> = Vec::new();
    let mut rules = Vec::new();
    let mut sites = 0usize;
    // Statements: split on separators outside strings (the lexer already knows strings).
    let all = lex(src).map_err(|(at, msg)| ParseError {
        stmt: src[..at].matches(['\n', ';']).count() + 1,
        near: src[at..].chars().take(24).collect(),
        msg,
    })?;
    let mut stmts: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    let mut first: Option<usize> = None;
    for t in &all {
        match t.tok {
            Tok::Sep => {
                if let Some(f) = first.take() {
                    stmts.push((f, t.at));
                }
                start = t.at + 1;
            }
            _ if first.is_none() => first = Some(t.at.max(start)),
            _ => {}
        }
    }
    if let Some(f) = first {
        stmts.push((f, src.len()));
    }
    if stmts.is_empty() {
        return Err(ParseError {
            stmt: 1,
            near: String::new(),
            msg: "empty program: write at least one rule, e.g. when enabled(button \"OK\") do click button \"OK\", stop".into(),
        });
    }
    for (n, (a, b)) in stmts.iter().enumerate() {
        let text = &src[*a..*b];
        let toks = lex(text).map_err(|(at, msg)| ParseError {
            stmt: n + 1,
            near: text[at..].chars().take(24).collect(),
            msg,
        })?;
        let mut p = P {
            toks,
            i: 0,
            src: text,
            stmt: n + 1,
            slots: &mut slots,
            sites: &mut sites,
        };
        let w = p.ident("a statement: when, on, every, after, let, var or program")?;
        match w.as_str() {
            "program" => {
                if n != 0 {
                    return p.err("program options go in the first statement");
                }
                p.header(&mut header)?;
            }
            "let" | "var" => {
                let name = p.ident("a name after let")?;
                if ["t", "clock", "pointer", "true", "false", "none", "hour", "minute", "second"].contains(&name.as_str())
                    || ACTIONS.contains(&name.as_str())
                {
                    p.i -= 1;
                    return p.err(format!("\"{name}\" is a reserved word; pick another name"));
                }
                if p.slots.iter().any(|s| s.name == name) {
                    p.i -= 1;
                    return p.err(format!("{name} is already declared"));
                }
                if !p.eat_sym("=") {
                    return p.err(format!("{w} {name} = VALUE"));
                }
                let expr = p.expr()?;
                if !p.done() {
                    return p.err("extra words after the value");
                }
                p.slots.push(Slot {
                    name,
                    expr,
                    var: w == "var",
                });
            }
            "when" | "on" | "while" | "if" => {
                let cond = p.expr()?;
                if !p.eat_word("do") {
                    return p.err(format!("{w} CONDITION do ACTIONS: 'do' is missing"));
                }
                let actions = p.actions()?;
                let mut r = Rule {
                    trigger: if w == "on" { Trigger::On(cond) } else { Trigger::When(cond) },
                    actions,
                    cooldown_ms: None,
                    until: None,
                    for_ms: None,
                    max: None,
                    start_ms: 0,
                    now: false,
                    src: text.trim().to_string(),
                };
                p.mods(&mut r)?;
                rules.push(r);
            }
            "every" | "after" => {
                let d = p.duration(&w)?;
                if d == 0 && w == "every" {
                    p.i -= 1;
                    return p.err("every needs a time above 0");
                }
                if !p.eat_word("do") {
                    return p.err(format!("{w} DUR do ACTIONS: 'do' is missing"));
                }
                let actions = p.actions()?;
                let mut r = Rule {
                    trigger: if w == "every" { Trigger::Every(d) } else { Trigger::After(d) },
                    actions,
                    cooldown_ms: None,
                    until: None,
                    for_ms: None,
                    max: if w == "after" { Some(1) } else { None },
                    start_ms: 0,
                    now: false,
                    src: text.trim().to_string(),
                };
                p.mods(&mut r)?;
                rules.push(r);
            }
            "do" => return p.err("a rule starts with when, on, every or after: when COND do ACTIONS"),
            _ => {
                p.i -= 1;
                return p.err(format!(
                    "unknown statement \"{w}\"; start with when, on, every, after, let, var or program"
                ));
            }
        }
    }
    if rules.is_empty() {
        return Err(ParseError {
            stmt: stmts.len(),
            near: String::new(),
            msg: "no rule: add one that starts with when, on, every or after".into(),
        });
    }
    Ok(Program {
        header,
        slots,
        rules,
        sites,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(s: &str) -> Program {
        parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    fn bad(s: &str) -> String {
        match parse(s) {
            Ok(p) => panic!("parsed: {s} -> {p:?}"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn fire_rule() {
        let p = ok(r#"when has(value(e5), "🔥") do delete all "🔥" in e5"#);
        assert_eq!(p.rules.len(), 1);
        match &p.rules[0].actions[0] {
            Action::Delete { field, all, .. } => {
                assert_eq!(*field, ElemRef::Ref(5));
                assert!(*all);
            }
            a => panic!("{a:?}"),
        }
    }

    #[test]
    fn timer_with_two_actions() {
        let p = ok("every 50s do press ctrl+end in e5, type '🐛' in e5");
        let r = &p.rules[0];
        assert_eq!(r.trigger, Trigger::Every(50_000));
        assert_eq!(r.actions.len(), 2);
        assert_eq!(
            r.actions[0],
            Action::Press {
                chord: "ctrl+end".into(),
                field: Some(ElemRef::Ref(5))
            }
        );
    }

    #[test]
    fn spaced_units_and_mods() {
        let p = ok("when t > 1 do press space every 200 ms for 2 min max 5 times");
        let r = &p.rules[0];
        assert_eq!(r.cooldown_ms, Some(200));
        assert_eq!(r.for_ms, Some(120_000));
        assert_eq!(r.max, Some(5));
    }

    #[test]
    fn dino_program() {
        let p = ok(
            "program dino for 3m tick 60\nlet o = blob(#535353~40 in 140,250,300,60)\nwhen o.left < 140 + 30 + 0.14 * abs(o.vx) do press space every 150ms",
        );
        assert_eq!(p.header.name.as_deref(), Some("dino"));
        assert_eq!(p.header.life_ms, Some(180_000));
        assert_eq!(p.header.tick_hz, Some(60));
        assert_eq!(p.slots.len(), 1);
        assert_eq!(p.sites, 1);
    }

    #[test]
    fn click_positions() {
        let p = ok("let m = blob(#8d6e63 in 0,0,600,400); when m do click m, wait 50ms, click 10,20 then click m.x, m.y + 5");
        let a = &p.rules[0].actions;
        assert_eq!(a.len(), 4);
        assert!(matches!(a[0], Action::Click { pos: Pos::At(_), .. }));
        assert!(matches!(a[2], Action::Click { pos: Pos::Xy(..), .. }));
        assert!(matches!(a[3], Action::Click { pos: Pos::Xy(..), .. }));
    }

    #[test]
    fn named_elements_and_dialogs() {
        ok("on enabled(button \"Continue\") do click button \"Continue\", stop");
        ok("when dialog(\"Session expiring\") do press escape every 1s");
        ok("on text(400,80,300,40) matches '*level 16*' do wake 'level 16 is up: {text(400,80,300,40)}'");
    }

    #[test]
    fn hold_and_vars() {
        let p = ok(
            "var n = 0; let car = blob(#1e88e5 in 0,200,1000,80); when car.x + car.vx * car.vx / 1600 < 800 do hold right; on car and abs(car.vx) < 5 and t > 1 do wake 'stopped at {car.x}', set n = n + 1",
        );
        assert_eq!(p.slots.len(), 2);
        assert!(p.slots[0].var && !p.slots[1].var);
    }

    #[test]
    fn interpolation_parts() {
        let p = ok("var n = 3; every 1s do note 'n={n} {{x}}'");
        match &p.rules[0].actions[0] {
            Action::Note(Expr::Interp(parts)) => {
                assert_eq!(parts.len(), 3);
                assert_eq!(parts[2], Part::Lit(" {x}".into()));
            }
            a => panic!("{a:?}"),
        }
    }

    #[test]
    fn gesture_is_checked_at_parse() {
        ok("on t > 1 do gesture 'circle r100 t700' at 300,300, stop");
        let e = bad("on t > 1 do gesture 'squiggle r100'");
        assert!(e.contains("unknown gesture"), "{e}");
    }

    #[test]
    fn helpful_errors() {
        let e = bad("when t > 1 do press space evry 5s");
        assert!(e.contains("unknown word \"evry\"") && e.contains("every"), "{e}");
        let e = bad("when t > 1 press space");
        assert!(e.contains("'do' is missing"), "{e}");
        let e = bad("every 50 do type 'x'");
        assert!(e.contains("needs a unit"), "{e}");
        let e = bad("when o.left < 5 do press space");
        assert!(e.contains("unknown name \"o\""), "{e}");
        let e = bad("let o = blob(#53535 in 0,0,1,1); when o do click o");
        assert!(e.contains("bad colour"), "{e}");
        let e = bad("when blob(#535353 in 0,0,0,10) do click 1,1");
        assert!(e.contains("width and height"), "{e}");
        let e = bad("when x do jump");
        assert!(e.contains("statement 1"), "{e}");
        let e = bad("let x = 1; when x do jump");
        assert!(e.contains("unknown action \"jump\""), "{e}");
        let e = bad("let o = 1; set o = 2");
        assert!(e.contains("unknown statement \"set\""), "{e}");
        let e = bad("let o = 1; when o do set o = 2");
        assert!(e.contains("only a var can be set"), "{e}");
        let e = bad("when t > 1 do type 'unclosed");
        assert!(e.contains("not closed"), "{e}");
        let e = bad("when o.lft < 1 do stop");
        assert!(e.contains("unknown name"), "{e}");
        let e = bad("let o = blob(#fff in all); when o.lft < 1 do stop");
        assert!(e.contains("unknown field .lft"), "{e}");
        let e = bad("let a = 1");
        assert!(e.contains("no rule"), "{e}");
        let e = bad("");
        assert!(e.contains("empty program"), "{e}");
        let e = bad("when t>1 do stop; program x");
        assert!(e.contains("first statement"), "{e}");
        let e = bad("when foo(1) do stop");
        assert!(e.contains("unknown function foo()"), "{e}");
    }

    #[test]
    fn error_names_the_statement() {
        let e = parse("let o = blob(#fff in all)\nwhen o do click o\nevery 5 do stop").unwrap_err();
        assert_eq!(e.stmt, 3);
    }

    #[test]
    fn colours_and_refs_lex() {
        let t = lex("#fff~10 e12 e 3.5s 60hz").unwrap();
        assert_eq!(t[0].tok, Tok::Color(0xFFFFFF, 10));
        assert_eq!(t[1].tok, Tok::Ref(12));
        assert_eq!(t[2].tok, Tok::Ident("e".into()));
        assert_eq!(t[3].tok, Tok::Dur(3500));
        assert_eq!(t[4].tok, Tok::Num(60.0));
    }

    #[test]
    fn separators_inside_strings_stay() {
        let p = ok("on t > 0 do type 'a;b' in e1");
        match &p.rules[0].actions[0] {
            Action::Type { text: Expr::Str(s), .. } => assert_eq!(s, "a;b"),
            a => panic!("{a:?}"),
        }
    }
}
