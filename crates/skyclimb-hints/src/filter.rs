//! Narrowing what gets a tag as the user says more: "show numbers for buttons", "only the toolbar",
//! "links in the sidebar".

use crate::node::{HintNode, NodeKey, role};

/// A family of controls the user can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Button,
    Link,
    Checkbox,
    Radio,
    /// Text boxes, documents and spinners: places that take typing.
    Field,
    /// List, data and tree items.
    Item,
    MenuItem,
    Tab,
    Combo,
    Slider,
}

impl Kind {
    pub fn matches(self, ct: i32) -> bool {
        use role::*;
        match self {
            Kind::Button => matches!(ct, BUTTON | SPLITBUTTON),
            Kind::Link => ct == LINK,
            Kind::Checkbox => ct == CHECKBOX,
            Kind::Radio => ct == RADIO,
            Kind::Field => matches!(ct, EDIT | DOCUMENT | SPINNER),
            Kind::Item => matches!(ct, LISTITEM | DATAITEM | TREEITEM),
            Kind::MenuItem => ct == MENUITEM,
            Kind::Tab => ct == TAB,
            Kind::Combo => ct == COMBOBOX,
            Kind::Slider => ct == SLIDER,
        }
    }

    /// A spoken family name, singular or plural ("buttons", "check box", "text fields").
    pub fn parse(word: &str) -> Option<Kind> {
        let w = norm(word);
        let w = w.trim_end_matches(" es").trim();
        Some(match w {
            "button" | "buttons" => Kind::Button,
            "link" | "links" | "hyperlink" | "hyperlinks" => Kind::Link,
            "checkbox" | "checkboxes" | "check box" | "check boxes" | "tick box" | "tick boxes" => Kind::Checkbox,
            "radio" | "radios" | "radio button" | "radio buttons" | "option" | "options" => Kind::Radio,
            "field" | "fields" | "text field" | "text fields" | "text box" | "text boxes" | "box" | "boxes" | "edit" | "edits"
            | "input" | "inputs" => Kind::Field,
            "item" | "items" | "list item" | "list items" | "row" | "rows" | "file" | "files" => Kind::Item,
            "menu item" | "menu items" | "command" | "commands" => Kind::MenuItem,
            "tab" | "tabs" => Kind::Tab,
            "combo" | "combos" | "combo box" | "combo boxes" | "dropdown" | "dropdowns" | "drop down" | "drop downs" => Kind::Combo,
            "slider" | "sliders" => Kind::Slider,
            _ => return None,
        })
    }
}

/// The part of the window the tags are limited to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Within {
    /// Inside any container of this role ("the toolbar": `role::TOOLBAR`). `role::WINDOW` means a
    /// window nested inside the front window (a dialog), never the front window itself.
    Role(i32),
    /// Inside this element (a container the user picked by number).
    Node(NodeKey),
    /// Inside a container whose name contains this text, any case ("only the Favorites pane").
    Name(String),
}

/// What the user asked to see. The default shows every taggable control.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Empty: any kind.
    pub kinds: Vec<Kind>,
    pub within: Option<Within>,
    /// Only controls whose name contains this text, any case.
    pub name: Option<String>,
}

fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for w in s
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&w);
    }
    out
}

/// Containers a user names by role.
fn container(phrase: &str) -> Option<i32> {
    Some(match phrase {
        "toolbar" | "tool bar" | "toolbars" | "ribbon" => role::TOOLBAR,
        "menu bar" | "menubar" | "menus" => role::MENUBAR,
        "menu" | "popup" | "pop up" | "context menu" => role::MENU,
        "status bar" | "statusbar" => role::STATUSBAR,
        "title bar" | "titlebar" => role::TITLEBAR,
        "tab bar" | "tab strip" | "tab list" => role::TABLIST,
        "list" | "file list" => role::LIST,
        "tree" | "folder tree" => role::TREE,
        "table" | "grid" => role::DATAGRID,
        "dialog" | "dialogue" | "dialog box" | "popup window" => role::WINDOW,
        "page" | "document" => role::DOCUMENT,
        "header" => role::HEADER,
        _ => return None,
    })
}

impl Filter {
    pub fn all() -> Filter {
        Filter::default()
    }

    pub fn is_all(&self) -> bool {
        self.kinds.is_empty() && self.within.is_none() && self.name.is_none()
    }

    /// Read what follows "show numbers" or "only": "for buttons", "buttons and links", "only the
    /// toolbar", "in the toolbar", "buttons in the toolbar", "links in the Favorites pane". `None` when
    /// nothing in it names a kind or a place.
    pub fn parse(phrase: &str) -> Option<Filter> {
        let p = norm(phrase);
        let mut words: Vec<&str> = p.split(' ').filter(|w| !w.is_empty()).collect();
        while let Some(&w) = words.first() {
            if matches!(
                w,
                "show" | "numbers" | "number" | "hints" | "for" | "the" | "only" | "just" | "on" | "all"
            ) {
                words.remove(0);
            } else {
                break;
            }
        }
        if words.is_empty() {
            return None;
        }
        // Split at the first "in" / "inside" / "within" / "on": kinds before, place after.
        let at = words.iter().position(|w| matches!(*w, "in" | "inside" | "within" | "on" | "of"));
        let (kinds_part, place_part) = match at {
            Some(i) => (&words[..i], Some(&words[i + 1..])),
            None => (&words[..], None),
        };
        let mut f = Filter::default();
        let kinds_text = kinds_part.join(" ");
        let mut rest_is_place = false;
        if !kinds_text.is_empty() {
            for chunk in kinds_text.split(" and ").flat_map(|c| c.split(" or ")) {
                let c = chunk.trim();
                if c.is_empty() {
                    continue;
                }
                match Kind::parse(c) {
                    Some(k) => {
                        if !f.kinds.contains(&k) {
                            f.kinds.push(k);
                        }
                    }
                    None => rest_is_place = true,
                }
            }
        }
        let place: Option<String> = match place_part {
            Some(p) => Some(p.iter().filter(|w| **w != "the").copied().collect::<Vec<_>>().join(" ")),
            // "only the toolbar": no kind words, the whole phrase is the place.
            None if rest_is_place && f.kinds.is_empty() => Some(kinds_text.trim_start_matches("the ").to_string()),
            None if rest_is_place => return None,
            None => None,
        };
        if let Some(pl) = place.filter(|p| !p.is_empty()) {
            f.within = Some(match container(&pl) {
                Some(r) => Within::Role(r),
                None => {
                    let pl = pl
                        .trim_end_matches(" pane")
                        .trim_end_matches(" panel")
                        .trim_end_matches(" section")
                        .trim_end_matches(" area");
                    Within::Name(pl.to_string())
                }
            });
        }
        (!f.is_all()).then_some(f)
    }

    /// This filter narrowed by `more`: kinds intersect (or take `more`'s when this has none), the place
    /// and name are replaced when `more` gives them.
    pub fn narrow(&self, more: &Filter) -> Filter {
        let kinds = match (self.kinds.is_empty(), more.kinds.is_empty()) {
            (_, true) => self.kinds.clone(),
            (true, false) => more.kinds.clone(),
            (false, false) => {
                let both: Vec<Kind> = self.kinds.iter().copied().filter(|k| more.kinds.contains(k)).collect();
                if both.is_empty() { more.kinds.clone() } else { both }
            }
        };
        Filter {
            kinds,
            within: more.within.clone().or_else(|| self.within.clone()),
            name: more.name.clone().or_else(|| self.name.clone()),
        }
    }

    /// Whether node `i` passes. Walks its ancestors for `within`.
    pub fn accepts(&self, i: usize, nodes: &[HintNode]) -> bool {
        let n = &nodes[i];
        if !self.kinds.is_empty() && !self.kinds.iter().any(|k| k.matches(n.control_type)) {
            return false;
        }
        if let Some(want) = &self.name {
            let w = want.to_lowercase();
            if !n.name.to_lowercase().contains(&w) {
                return false;
            }
        }
        let Some(w) = &self.within else { return true };
        let mut cur = n.parent.filter(|&p| p < i);
        let mut steps = 0;
        while let Some(a) = cur {
            let an = &nodes[a];
            let hit = match w {
                Within::Role(r) if *r == role::WINDOW => an.control_type == role::WINDOW && an.parent.is_some(),
                Within::Role(r) => an.control_type == *r,
                Within::Node(k) => an.key == *k,
                Within::Name(s) => !s.is_empty() && an.name.to_lowercase().contains(&s.to_lowercase()),
            };
            if hit {
                return true;
            }
            steps += 1;
            if steps > 1024 {
                break;
            }
            cur = an.parent.filter(|&p| p < a);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases() {
        assert_eq!(
            Filter::parse("for buttons"),
            Some(Filter {
                kinds: vec![Kind::Button],
                ..Filter::default()
            })
        );
        assert_eq!(
            Filter::parse("only the toolbar"),
            Some(Filter {
                within: Some(Within::Role(role::TOOLBAR)),
                ..Filter::default()
            })
        );
        assert_eq!(
            Filter::parse("buttons and links in the toolbar"),
            Some(Filter {
                kinds: vec![Kind::Button, Kind::Link],
                within: Some(Within::Role(role::TOOLBAR)),
                name: None,
            })
        );
        assert_eq!(
            Filter::parse("links in the Favorites pane"),
            Some(Filter {
                kinds: vec![Kind::Link],
                within: Some(Within::Name("favorites".into())),
                name: None,
            })
        );
        assert_eq!(Filter::parse("check boxes").unwrap().kinds, vec![Kind::Checkbox]);
        assert_eq!(Filter::parse("show numbers"), None);
        assert_eq!(Filter::parse("for frobnicators and buttons"), None);
    }

    #[test]
    fn narrowing_keeps_the_place() {
        let a = Filter::parse("only the toolbar").unwrap();
        let b = a.narrow(&Filter::parse("buttons").unwrap());
        assert_eq!(b.kinds, vec![Kind::Button]);
        assert_eq!(b.within, Some(Within::Role(role::TOOLBAR)));
    }
}
