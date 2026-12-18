//! One "show numbers" session: the tags on screen, keeping them right while the window scrolls or
//! changes, resolving what the user says, and deciding when they go away.
//!
//! Numbers stay put while they can. When the window scrolls or changes, controls that are still there
//! keep their label and only move; new controls get labels never used before in this session, so a
//! number said a moment late can never reach a different control than the one it was on. When most of
//! the window changed (or a filter is applied) everything is numbered afresh as a new generation, and
//! speech that started before the new tags were on screen is refused as stale.

use std::collections::{HashMap, HashSet};

use crate::filter::Filter;
use crate::geom::Rect;
use crate::label::{self, Pool, Scheme};
use crate::node::{HintNode, NodeKey, role};
use crate::order::reading_order;
use crate::place::{self, Item, Spot, TagStyle};
use crate::select::{self, Frame, SelectOptions};

/// When tags go away.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Expiry {
    /// Hide after this long with nothing said. `None` keeps them until hidden.
    pub idle_ms: Option<u64>,
    /// Hide once a tag has been acted on (Voice Access does; the spec's rule).
    pub after_action: bool,
    /// Number afresh when more than this share of the tags would be new after a change.
    pub renumber_above: f32,
}

impl Default for Expiry {
    fn default() -> Expiry {
        Expiry {
            idle_ms: Some(120_000),
            after_action: true,
            renumber_above: 0.5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    pub scheme: Scheme,
    pub select: SelectOptions,
    pub style: TagStyle,
    pub expiry: Expiry,
    /// Most tags shown at once. The rest are counted in [`Hints::hidden`].
    pub max_tags: usize,
    /// How long the overlay takes to show tags (its fade in): speech that began before `shown + this`
    /// may not have seen them.
    pub settle_ms: u64,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            scheme: Scheme::Numbers,
            select: SelectOptions::default(),
            style: TagStyle::default(),
            expiry: Expiry::default(),
            max_tags: 400,
            settle_ms: 100,
        }
    }
}

/// One tag on screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Tag {
    pub label: String,
    /// The engine's element key (RuntimeId, ControlType).
    pub key: NodeKey,
    /// Index into the node list it was made from.
    pub node: usize,
    /// The visible part of the control.
    pub target: Rect,
    /// Where the tag is drawn.
    pub tag: Rect,
    pub spot: Spot,
    pub crowded: bool,
    pub control_type: i32,
    pub name: String,
}

/// Why tags went away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Hidden,
    Acted,
    Idle,
    /// The front window changed or closed.
    WindowChanged,
    /// Nothing left to tag.
    Empty,
}

/// What the overlay must do after a call.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    /// Nothing changed on screen.
    Same,
    /// Same labels in the same order, some tags moved: update the overlay's tag rects in place.
    Moved,
    /// Labels were added or removed (same generation): send the full tag list.
    Changed,
    /// Everything was numbered afresh (new generation): send the full tag list.
    Renumbered,
    /// Remove the tags.
    Cleared(Reason),
}

/// What a spoken label refers to.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolution {
    /// Act on this element (through the engine's normal `act` path).
    Hit {
        label: String,
        key: NodeKey,
        node: usize,
        target: Rect,
        /// The words were heard as this other label and corrected ("30" heard, 13 meant).
        corrected_from: Option<String>,
        /// Heard from sounds recognisers often confuse: say the label back before acting.
        unsure: bool,
    },
    /// The label was shown in this session but its control has gone.
    Gone { label: String },
    /// No tag has this label.
    NoSuch { label: String },
    /// The speech started before the current tags were on screen.
    Stale { label: String },
    /// No tags are showing.
    NotShowing,
    /// The words are not a label.
    NotALabel,
}

/// A live hint session.
#[derive(Debug, Clone)]
pub struct Hints {
    opts: Options,
    filter: Filter,
    tags: Vec<Tag>,
    generation: u32,
    /// When the current generation was put on screen (caller's clock, milliseconds).
    shown_at: u64,
    last_activity: u64,
    /// Every label given out in this generation, and the key it pointed at.
    issued: HashMap<String, NodeKey>,
    pool: Pool,
    hidden: usize,
    active: bool,
    view: Rect,
}

struct Built {
    tags: Vec<Tag>,
    hidden: usize,
    view: Rect,
}

/// Select, order, cap. Returns candidates as (node, visible, scale) in reading order.
fn chosen(nodes: &[HintNode], frame: &Frame, filter: &Filter, opts: &Options) -> (Vec<select::Candidate>, usize) {
    let (cands, _) = select::candidates(nodes, frame, filter, &opts.select);
    let items: Vec<(usize, Rect)> = cands.iter().map(|c| (c.node, c.visible)).collect();
    let parents: Vec<Option<usize>> = nodes.iter().map(|n| n.parent).collect();
    let order = reading_order(&items, &parents);
    let mut out: Vec<select::Candidate> = order.into_iter().map(|k| cands[k]).collect();
    let hidden = out.len().saturating_sub(opts.max_tags);
    out.truncate(opts.max_tags);
    (out, hidden)
}

fn build(nodes: &[HintNode], frame: &Frame, cands: &[select::Candidate], labels: Vec<String>, opts: &Options, hidden: usize) -> Built {
    let items: Vec<Item> = cands
        .iter()
        .zip(&labels)
        .map(|(c, l)| Item {
            target: c.visible,
            label: l,
            scale: c.scale,
            role: nodes[c.node].control_type,
            name: &nodes[c.node].name,
        })
        .collect();
    let view = frame.view();
    // Static text outside controls (the words around inline links): tags should not cover it. Text
    // inside a tagged control is already that control's caption.
    let ink: Vec<Rect> = nodes
        .iter()
        .filter(|n| {
            n.control_type == role::TEXT
                && !n.offscreen
                && !n.name.trim().is_empty()
                && !n.rect.is_empty()
                && n.parent.is_none_or(|p| !nodes[p].taggable())
        })
        .map(|n| n.rect)
        .take(4000)
        .collect();
    let placed = place::place_with_ink(&items, view, &select::blockers(nodes, frame), &ink, &opts.style);
    let tags = cands
        .iter()
        .zip(labels)
        .zip(placed)
        .map(|((c, label), p)| Tag {
            label,
            key: nodes[c.node].key.clone(),
            node: c.node,
            target: c.visible,
            tag: p.tag,
            spot: p.spot,
            crowded: p.crowded,
            control_type: nodes[c.node].control_type,
            name: nodes[c.node].name.clone(),
        })
        .collect();
    Built { tags, hidden, view }
}

impl Hints {
    /// "show numbers" (with an optional filter): tag the window's controls. `now_ms` is the caller's
    /// clock; the tags count as shown `settle_ms` later.
    pub fn show(nodes: &[HintNode], frame: &Frame, filter: Filter, opts: Options, now_ms: u64) -> Hints {
        let (cands, hidden) = chosen(nodes, frame, &filter, &opts);
        let pool = Pool::new(opts.scheme, cands.len());
        let mut h = Hints {
            opts,
            filter,
            tags: Vec::new(),
            generation: 0,
            shown_at: now_ms + opts.settle_ms,
            last_activity: now_ms,
            issued: HashMap::new(),
            pool,
            hidden,
            active: false,
            view: frame.view(),
        };
        h.number_afresh(nodes, frame, &cands, now_ms);
        h
    }

    fn number_afresh(&mut self, nodes: &[HintNode], frame: &Frame, cands: &[select::Candidate], now_ms: u64) {
        self.pool = Pool::new(self.opts.scheme, cands.len());
        self.issued.clear();
        let none = HashSet::new();
        let labels: Vec<String> = (0..cands.len()).map_while(|_| self.pool.take(&none)).collect();
        let cands = &cands[..labels.len()];
        let b = build(nodes, frame, cands, labels, &self.opts, self.hidden);
        for t in &b.tags {
            self.issued.insert(t.label.clone(), t.key.clone());
        }
        self.tags = b.tags;
        self.hidden = b.hidden + (self.tags.len()..cands.len()).len();
        self.view = b.view;
        self.generation += 1;
        self.shown_at = now_ms + self.opts.settle_ms;
        self.last_activity = now_ms;
        self.active = !self.tags.is_empty();
    }

    pub fn tags(&self) -> &[Tag] {
        &self.tags
    }

    /// The tag with this label.
    pub fn tag(&self, label: &str) -> Option<&Tag> {
        self.tags.iter().find(|t| t.label == label)
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// When the current tags count as on screen (caller's clock).
    pub fn shown_at(&self) -> u64 {
        self.shown_at
    }

    /// Correct the shown time once the overlay reports its first frame.
    pub fn set_shown_at(&mut self, ms: u64) {
        self.shown_at = ms;
    }

    /// Tags left out because of `max_tags`.
    pub fn hidden(&self) -> usize {
        self.hidden
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn filter(&self) -> &Filter {
        &self.filter
    }

    /// Where the tags may be drawn (the window on its monitors).
    pub fn view(&self) -> Rect {
        self.view
    }

    /// The user said something (anything): push back the idle expiry.
    pub fn touch(&mut self, now_ms: u64) {
        self.last_activity = now_ms;
    }

    /// "show numbers for buttons" while tags show: narrow (or replace) the filter and number afresh.
    pub fn narrow(&mut self, nodes: &[HintNode], frame: &Frame, more: &Filter, now_ms: u64) -> Update {
        self.filter = self.filter.narrow(more);
        self.refilter(nodes, frame, now_ms)
    }

    /// Replace the filter and number afresh ("show all numbers").
    pub fn set_filter(&mut self, nodes: &[HintNode], frame: &Frame, filter: Filter, now_ms: u64) -> Update {
        self.filter = filter;
        self.refilter(nodes, frame, now_ms)
    }

    fn refilter(&mut self, nodes: &[HintNode], frame: &Frame, now_ms: u64) -> Update {
        let (cands, hidden) = chosen(nodes, frame, &self.filter, &self.opts);
        self.hidden = hidden;
        self.number_afresh(nodes, frame, &cands, now_ms);
        if self.tags.is_empty() {
            self.active = false;
            return Update::Cleared(Reason::Empty);
        }
        Update::Renumbered
    }

    /// The window scrolled, resized or changed: re-read nodes and keep labels where controls remain.
    pub fn refresh(&mut self, nodes: &[HintNode], frame: &Frame, now_ms: u64) -> Update {
        if !self.active {
            return Update::Same;
        }
        let (cands, hidden) = chosen(nodes, frame, &self.filter, &self.opts);
        if cands.is_empty() {
            self.active = false;
            self.tags.clear();
            return Update::Cleared(Reason::Empty);
        }
        let old: HashMap<&NodeKey, &str> = self.tags.iter().map(|t| (&t.key, t.label.as_str())).collect();
        let kept = cands.iter().filter(|c| old.contains_key(&nodes[c.node].key)).count();
        let fresh = cands.len() - kept;
        let letters_full = self.pool.capacity().is_some_and(|cap| self.issued.len() + fresh > cap);
        if kept == 0 || fresh as f32 > self.opts.expiry.renumber_above * cands.len() as f32 || letters_full {
            self.hidden = hidden;
            self.number_afresh(nodes, frame, &cands, now_ms);
            return Update::Renumbered;
        }
        let used: HashSet<String> = self.issued.keys().cloned().collect();
        let mut labels = Vec::with_capacity(cands.len());
        for c in &cands {
            let l = match old.get(&nodes[c.node].key) {
                Some(l) => l.to_string(),
                None => match self.pool.take(&used) {
                    Some(l) => l,
                    None => {
                        self.hidden = hidden;
                        self.number_afresh(nodes, frame, &cands, now_ms);
                        return Update::Renumbered;
                    }
                },
            };
            labels.push(l);
        }
        let b = build(nodes, frame, &cands, labels, &self.opts, hidden);
        for t in &b.tags {
            self.issued.entry(t.label.clone()).or_insert_with(|| t.key.clone());
        }
        let same_labels = b.tags.len() == self.tags.len() && b.tags.iter().zip(&self.tags).all(|(a, o)| a.label == o.label);
        let same_rects = same_labels && b.tags.iter().zip(&self.tags).all(|(a, o)| a.tag == o.tag && a.target == o.target);
        self.tags = b.tags;
        self.hidden = b.hidden;
        self.view = b.view;
        if same_rects {
            Update::Same
        } else if same_labels {
            Update::Moved
        } else {
            Update::Changed
        }
    }

    /// Resolve spoken words to a tag. `heard_at_ms` is when the speech started (caller's clock).
    pub fn resolve(&self, spoken: &str, heard_at_ms: u64) -> Resolution {
        if !self.active {
            return Resolution::NotShowing;
        }
        let Some(h) = label::hear(spoken, self.opts.scheme) else {
            return Resolution::NotALabel;
        };
        let hit = |t: &Tag, corrected: Option<String>| Resolution::Hit {
            label: t.label.clone(),
            key: t.key.clone(),
            node: t.node,
            target: t.target,
            corrected_from: corrected,
            unsure: h.unsure,
        };
        if heard_at_ms < self.shown_at {
            return Resolution::Stale { label: h.label };
        }
        if let Some(t) = self.tag(&h.label) {
            return hit(t, None);
        }
        if let Some(alt) = &h.alt
            && let Some(t) = self.tag(alt)
        {
            return hit(t, Some(h.label.clone()));
        }
        if self.issued.contains_key(&h.label) {
            return Resolution::Gone { label: h.label };
        }
        Resolution::NoSuch { label: h.label }
    }

    /// A tag was acted on.
    pub fn acted(&mut self, now_ms: u64) -> Update {
        self.last_activity = now_ms;
        if self.opts.expiry.after_action && self.active {
            return self.clear(Reason::Acted);
        }
        Update::Same
    }

    /// Call now and then (each second is plenty): idle expiry.
    pub fn tick(&mut self, now_ms: u64) -> Update {
        if self.active
            && let Some(idle) = self.opts.expiry.idle_ms
            && now_ms.saturating_sub(self.last_activity) >= idle
        {
            return self.clear(Reason::Idle);
        }
        Update::Same
    }

    /// The front window changed or closed.
    pub fn window_changed(&mut self) -> Update {
        if self.active {
            self.clear(Reason::WindowChanged)
        } else {
            Update::Same
        }
    }

    /// "hide numbers".
    pub fn hide(&mut self) -> Update {
        if self.active { self.clear(Reason::Hidden) } else { Update::Same }
    }

    fn clear(&mut self, why: Reason) -> Update {
        self.active = false;
        self.tags.clear();
        Update::Cleared(why)
    }
}
