//! Nearest-exemplar matching with static sentence embeddings (model2vec), kept
//! for measurement against the slot rules. No runtime is needed: a sentence
//! vector is the mean of int8 token vectors. The model is loaded from a local
//! directory holding `model.safetensors` and `tokenizer.json`; nothing is
//! fetched at run time.

use crate::canon::{Command, Via, strip_frames};
use crate::repair::Cleaned;
use crate::text;
use skyclimb_intent::{Context, Intent, Parsed, State, parse};
use std::collections::HashMap;
use std::path::Path;

pub struct Model {
    vocab: HashMap<String, u32>,
    unk: u32,
    dim: usize,
    /// Row-major int8 weights with one scale per row.
    rows: Vec<i8>,
    scales: Vec<f32>,
}

impl Model {
    pub fn load(dir: &Path) -> Result<Self, String> {
        let raw = std::fs::read(dir.join("model.safetensors")).map_err(|e| e.to_string())?;
        let n = u64::from_le_bytes(raw.get(..8).ok_or("short file")?.try_into().map_err(|_| "short file")?) as usize;
        let header: serde_json::Value = serde_json::from_slice(raw.get(8..8 + n).ok_or("bad header")?).map_err(|e| e.to_string())?;
        let t = header.get("embeddings").ok_or("no embeddings tensor")?;
        if t["dtype"] != "F32" {
            return Err("expected F32".into());
        }
        let shape: Vec<usize> = t["shape"]
            .as_array()
            .ok_or("no shape")?
            .iter()
            .filter_map(|v| v.as_u64().map(|v| v as usize))
            .collect();
        let (rows_n, dim) = match shape[..] {
            [r, d] => (r, d),
            _ => return Err("bad shape".into()),
        };
        let off: Vec<usize> = t["data_offsets"]
            .as_array()
            .ok_or("no offsets")?
            .iter()
            .filter_map(|v| v.as_u64().map(|v| v as usize))
            .collect();
        let data = raw.get(8 + n + off[0]..8 + n + off[1]).ok_or("bad offsets")?;
        if data.len() != rows_n * dim * 4 {
            return Err("size mismatch".into());
        }
        let mut rows = Vec::with_capacity(rows_n * dim);
        let mut scales = Vec::with_capacity(rows_n);
        for r in 0..rows_n {
            let row: Vec<f32> = (0..dim)
                .map(|k| {
                    let p = (r * dim + k) * 4;
                    f32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]])
                })
                .collect();
            let max = row.iter().fold(0f32, |m, v| m.max(v.abs())).max(1e-12);
            let scale = max / 127.0;
            scales.push(scale);
            rows.extend(row.iter().map(|v| (v / scale).round().clamp(-127.0, 127.0) as i8));
        }
        drop(raw);
        let tok: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("tokenizer.json")).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let map = tok["model"]["vocab"].as_object().ok_or("no vocab")?;
        let vocab: HashMap<String, u32> = map.iter().filter_map(|(k, v)| v.as_u64().map(|v| (k.clone(), v as u32))).collect();
        let unk = *vocab.get("[UNK]").ok_or("no [UNK]")?;
        Ok(Self {
            vocab,
            unk,
            dim,
            rows,
            scales,
        })
    }

    /// Bytes held: weights, scales and an estimate for the vocabulary map.
    pub fn bytes(&self) -> usize {
        self.rows.len() + self.scales.len() * 4 + self.vocab.keys().map(|k| k.len() + 48).sum::<usize>()
    }

    fn wordpiece(&self, word: &str, out: &mut Vec<u32>) {
        let chars: Vec<char> = word.chars().collect();
        let mut start = 0;
        let mut pieces = Vec::new();
        while start < chars.len() {
            let mut end = chars.len();
            let mut found = None;
            while start < end {
                let s: String = chars[start..end].iter().collect();
                let s = if start > 0 { format!("##{s}") } else { s };
                if let Some(&id) = self.vocab.get(&s) {
                    found = Some(id);
                    break;
                }
                end -= 1;
            }
            match found {
                Some(id) => {
                    pieces.push(id);
                    start = end;
                }
                None => {
                    out.push(self.unk);
                    return;
                }
            }
        }
        out.extend(pieces);
    }

    pub fn embed(&self, sentence: &str) -> Vec<f32> {
        let mut ids = Vec::new();
        let mut word = String::new();
        for c in sentence.chars().flat_map(char::to_lowercase) {
            if c.is_alphanumeric() {
                word.push(c);
            } else {
                if !word.is_empty() {
                    self.wordpiece(&word, &mut ids);
                    word.clear();
                }
                if c.is_ascii_punctuation() {
                    self.wordpiece(&c.to_string(), &mut ids);
                }
            }
        }
        if !word.is_empty() {
            self.wordpiece(&word, &mut ids);
        }
        let mut v = vec![0f32; self.dim];
        let mut n = 0;
        for id in ids.into_iter().filter(|&id| id != self.unk) {
            let r = id as usize;
            let s = self.scales[r];
            for (k, x) in v.iter_mut().enumerate() {
                *x += self.rows[r * self.dim + k] as f32 * s;
            }
            n += 1;
        }
        if n > 0 {
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
            v.iter_mut().for_each(|x| *x /= norm);
        }
        v
    }
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// The action an intent performs, for exemplar labels. "none" marks a
/// phrase that must go to the model.
pub fn label(intent: Option<&Intent>) -> String {
    match intent {
        None => "none".into(),
        Some(Intent::State { state, .. }) => match state {
            State::Maximize | State::ToggleMaximize => "maximize".into(),
            State::Minimize => "minimize".into(),
            _ => "restore".into(),
        },
        Some(i) => i.class().into(),
    }
}

pub struct Matcher {
    pub model: Model,
    pub exemplars: Vec<(Vec<f32>, String)>,
    pub min_cos: f32,
    pub min_margin: f32,
}

impl Matcher {
    pub fn new(model: Model, examples: &[(String, String)], min_cos: f32, min_margin: f32) -> Self {
        let exemplars = examples.iter().map(|(t, l)| (model.embed(t), l.clone())).collect();
        Self {
            model,
            exemplars,
            min_cos,
            min_margin,
        }
    }

    /// Nearest label, its cosine and the margin to the nearest other label.
    pub fn nearest(&self, sentence: &str) -> Option<(String, f32, f32)> {
        let v = self.model.embed(sentence);
        let mut best: HashMap<&str, f32> = HashMap::new();
        for (e, l) in &self.exemplars {
            let c = cosine(&v, e);
            let b = best.entry(l.as_str()).or_insert(f32::MIN);
            *b = b.max(c);
        }
        let mut all: Vec<(&str, f32)> = best.into_iter().collect();
        all.sort_by(|a, b| b.1.total_cmp(&a.1));
        let (l, c) = *all.first()?;
        let second = all.get(1).map_or(-1.0, |x| x.1);
        Some((l.to_string(), c, c - second))
    }

    /// Option B: nearest exemplar decides the action; rules fill the slots;
    /// the grammar validates the result. Words outside the slots are ignored,
    /// which is the point of this option and also its risk.
    pub fn matched(&self, cl: &Cleaned, ctx: &Context) -> Option<Command> {
        if cl.uncertain || cl.open_repair || cl.cancelled {
            return None;
        }
        let words: Vec<&str> = cl.toks.iter().map(|t| t.w.as_str()).collect();
        let s = strip_frames(&words);
        let sentence = s.join(" ");
        let (label, cos, margin) = self.nearest(&sentence)?;
        if cos < self.min_cos || margin < self.min_margin || label == "none" {
            return None;
        }
        let win = slot_window(s).unwrap_or_else(|| "this window".into());
        let canon = match label.as_str() {
            "snap" => format!("snap {win} to the {}", slot_zone(s)?),
            "maximize" | "minimize" | "restore" | "close" => format!("{label} {win}"),
            "launch" => format!("open {}", slot_app(s)?),
            "focus" => format!("switch to {}", slot_app(s).or_else(|| (win != "this window").then_some(win))?),
            "scroll" => format!("scroll {}", slot_dir(s)?),
            _ => return None,
        };
        match parse(&canon, ctx) {
            Parsed::Intent {
                intent,
                safety,
                needs_clause_end,
                remainder: None,
                ..
            } => Some(Command {
                intent,
                safety,
                canonical: canon,
                via: Via::Rewrite,
                remainder: None,
                needs_clause_end,
                confidence: (cos * 100.0) as u8,
            }),
            _ => None,
        }
    }
}

fn slot_app(s: &[&str]) -> Option<String> {
    (0..s.len()).find_map(|i| text::longest_words(s, i, text::apps()).map(|(k, _)| text::apps()[k].to_string()))
}

fn slot_window(s: &[&str]) -> Option<String> {
    if s.windows(2).any(|w| w == ["other", "window"] || w == ["other", "one"]) {
        return Some("the other window".into());
    }
    slot_app(s)
}

fn slot_zone(s: &[&str]) -> Option<String> {
    let v = s.iter().find_map(|w| match *w {
        "top" | "upper" => Some("top"),
        "bottom" | "lower" => Some("bottom"),
        _ => None,
    });
    let h = s.iter().find_map(|w| match *w {
        "left" => Some("left"),
        "right" => Some("right"),
        _ => None,
    });
    Some(match (v, h) {
        (Some(v), Some(h)) => format!("{v} {h}"),
        (None, Some(h)) => h.into(),
        (Some(v), None) => v.into(),
        (None, None) => {
            if s.iter().any(|w| matches!(*w, "center" | "centre" | "middle")) {
                "center".into()
            } else {
                return None;
            }
        }
    })
}

fn slot_dir(s: &[&str]) -> Option<String> {
    s.iter().find_map(|w| match *w {
        "up" => Some("up".to_string()),
        "down" => Some("down".to_string()),
        _ => None,
    })
}
