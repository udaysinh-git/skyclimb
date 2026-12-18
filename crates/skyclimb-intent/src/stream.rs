use super::*;

#[derive(Debug, Clone, Copy)]
pub struct Stability {
    pub fast_release_ms: u32,
    pub cautious_release_ms: u32,
}
impl Default for Stability {
    fn default() -> Self {
        Self {
            fast_release_ms: 180,
            cautious_release_ms: 320,
        }
    }
}
#[derive(Default)]
pub struct Stream {
    pub stability: Stability,
    pending: Option<(String, Option<u64>)>,
    fired: Option<(Intent, String)>,
    finished: bool,
    dictation: dictation::Dictation,
}
impl Stream {
    pub fn new(stability: Stability) -> Self {
        Self {
            stability,
            ..Self::default()
        }
    }
    /// After successful rollback only, finalize a forwarded intent in place of a normal release.
    pub fn accept_forward(&mut self, intent: &mut Intent) {
        self.dictation.accept(intent);
    }
    pub fn dictating(&self) -> bool {
        self.dictation.active
    }
    /// The keyboard focus moved to another window: what was dictated before can no longer be
    /// scratched (dictation itself stays on).
    pub fn forget_chunks(&mut self) {
        self.dictation.forget();
    }
    pub fn end_dictation(&mut self) {
        self.dictation.clear();
        self.reset()
    }
    pub fn reset(&mut self) {
        self.pending = None;
        self.fired = None;
        self.finished = false;
    }
}
/// Feed full replacement hypotheses with monotonic milliseconds. Always
/// pass VAD silence (zero during speech), resubmit on silence ticks and
/// submit the final text, including after an early action. Reset between utterances.
pub fn parse_stream(stream: &mut Stream, text: &str, ctx: &Context, now_ms: u64, silence_ms: u32, clause_end: bool) -> Option<Parsed> {
    parse_stream_inner(stream, text, ctx, now_ms, silence_ms, clause_end, false)
}

/// `parse_stream` with an explicit end of intent: the caller knows the request is complete and
/// the speaker is only closing it ("put it on the left, thanks"), and the command has read the
/// same for at least `fast_release_ms`. A reversible layout command (one that may speculate) is
/// then released as if the cautious silence gate had passed. Every other intent keeps its gates,
/// so launches, closes, keys, hints and edits still wait for the clause end.
pub fn parse_stream_ending(stream: &mut Stream, text: &str, ctx: &Context, now_ms: u64, silence_ms: u32) -> Option<Parsed> {
    parse_stream_inner(stream, text, ctx, now_ms, silence_ms, false, true)
}

fn parse_stream_inner(
    stream: &mut Stream,
    text: &str,
    ctx: &Context,
    now_ms: u64,
    silence_ms: u32,
    clause_end: bool,
    end_of_intent: bool,
) -> Option<Parsed> {
    if stream.finished {
        return None;
    }
    stream.finished = clause_end;
    if let Some((previous, heard)) = &stream.fired {
        if !clause_end {
            return None;
        }
        let remainder = if matches!(previous, Intent::Control { action: Control::Stop }) {
            let first = ctx
                .addressed(text)
                .unwrap_or(text)
                .trim_start_matches(|c: char| !c.is_alphanumeric());
            let word = first.split(|c: char| !c.is_alphanumeric()).next()?;
            if word.eq_ignore_ascii_case("stop") {
                let tail = first[word.len()..].trim_start();
                if !tail.contains(char::is_alphanumeric) {
                    return None;
                }
                Some(tail.to_owned())
            } else {
                None
            }
        } else {
            match parse(text, ctx) {
                Parsed::Intent { intent, remainder, .. } if &intent == previous => {
                    if remainder.is_none() && text == heard {
                        return None;
                    }
                    remainder
                }
                _ => None,
            }
        };
        return Some(Parsed::Handoff {
            transcript: text.into(),
            fired: previous.clone(),
            remainder,
        });
    }
    let Some(raw) = ctx.addressed(text) else {
        // An unaddressed revision also breaks stability.
        stream.pending = Some((String::new(), Some(now_ms)));
        return None;
    };
    let scratch = raw.len() <= 1024
        && stream.dictation.has_chunk()
        && matches!(
            hands::words(raw).as_str(),
            "scratch that" | "strike that" | "delete that" | "select that"
        );
    if stream.dictating() || scratch {
        if !clause_end {
            return None;
        }
        if text.trim().len() > 1024 {
            return None;
        }
        let addressed = hands::strip_sky(text);
        let body = addressed.unwrap_or(raw);
        let w = hands::words(body);
        let stop = dictation::is_stop_family(&w) || matches!(w.as_str(), "stop dictating" | "stop dictation");
        if !stop && (silence_ms == 0 || silence_ms < stream.stability.cautious_release_ms) {
            stream.finished = false;
            return None;
        }
        if addressed.is_some()
            && dictation::type_tail(body).is_none()
            && !matches!(
                hands::words(body).as_str(),
                "scratch that" | "delete that" | "strike that" | "select that" | "undo that" | "delete the last word"
            )
        {
            let mut parsed = parse(if ctx.require_sky { text } else { body }, ctx);
            if let Parsed::Intent {
                intent,
                span,
                needs_clause_end,
                ..
            } = &mut parsed
            {
                if !ctx.require_sky {
                    let offset = text.trim_end().len() - body.len();
                    *span = span.start + offset..span.end + offset;
                }
                *needs_clause_end = true;
                stream.dictation.clear();
                stream.dictation.accept(intent);
                return Some(parsed);
            }
            return None;
        }
        let intent = stream.dictation.commit(body)?;
        return Some(Parsed::Intent {
            safety: intent.safety(),
            intent,
            confidence: 100,
            span: text.trim_end().len() - body.len()..text.trim_end().len(),
            needs_clause_end: true,
            remainder: None,
            transcript: None,
        });
    }
    // Busy interruption consumes only the leading word, even if the first
    // hypothesis already contains more. Preserve the rest on finalization.
    if ctx.agent_busy
        && let Some(word) = raw.split(|ch: char| !ch.is_alphanumeric()).find(|w| !w.is_empty())
        && word.eq_ignore_ascii_case("stop")
        && (raw.len() > 1024
            || !matches!(
                hands::words(raw).as_str(),
                "stop listening" | "stop scrolling" | "stop dictating" | "stop dictation"
            ))
    {
        let start = text.trim_end().len() - raw.len() + raw.find(word)?;
        let intent = Intent::Control { action: Control::Stop };
        stream.fired = Some((intent.clone(), word.into()));
        let tail = &text[start + word.len()..];
        let remainder = (clause_end && tail.contains(char::is_alphanumeric)).then(|| tail.trim_start().to_owned());
        return Some(Parsed::Intent {
            intent,
            confidence: 100,
            span: start..start + word.len(),
            safety: Safety::Control,
            needs_clause_end: false,
            transcript: remainder.as_ref().map(|_| text.to_owned()),
            remainder,
        });
    }
    // Credit the first observation with the reported silence. A revision
    // during silence must earn a fresh interval, even across unknown text.
    if text.trim().len() > 1024 {
        stream.pending = Some((String::new(), Some(now_ms)));
        return None;
    }
    let revised_at = match &stream.pending {
        Some((previous, since)) if previous == text => *since,
        previous => {
            let start = previous.as_ref().map(|_| now_ms);
            stream.pending = Some((text.into(), start));
            start
        }
    };
    let mut parsed = parse(text, ctx);
    let Parsed::Intent {
        needs_clause_end, intent, ..
    } = &parsed
    else {
        return None;
    };
    let stop = matches!(intent, Intent::Control { action: Control::Stop });
    let threshold = if cautious(text) {
        stream.stability.cautious_release_ms
    } else {
        stream.stability.fast_release_ms
    };
    // An explicit end of intent stands in for the silence gate, for reversible layout only.
    let ending = end_of_intent && intent.can_speculate() && !*needs_clause_end && !stream.dictating();
    let unstable = !ending && !needs_clause_end && revised_at.is_some_and(|t| now_ms.saturating_sub(t) < threshold.into());
    if !ending && !(stop && clause_end) && (silence_ms == 0 || silence_ms < threshold || unstable) {
        // A caller may signal clause end before the gate opens. Allow a retry.
        stream.finished = false;
        return None;
    }
    if *needs_clause_end && !clause_end {
        return None;
    }
    if let Parsed::Intent { intent, .. } = &mut parsed {
        stream.dictation.accept(intent);
        stream.fired = Some((intent.clone(), text.into()));
    }
    Some(parsed)
}

fn cautious(text: &str) -> bool {
    grammar::normalize(text).split_whitespace().next_back().is_some_and(|word| {
        matches!(
            word,
            "left"
                | "right"
                | "top"
                | "bottom"
                | "up"
                | "down"
                | "center"
                | "window"
                | "side"
                | "and"
                | "then"
                | "to"
                | "on"
                | "the"
                | "of"
                | "from"
                | "in"
        ) || word.chars().all(char::is_numeric)
    })
}
