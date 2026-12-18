//! Plain text only. Reject suspicious input before truncation or punctuation removal.
fn suspicious(s: &str) -> bool {
    let lower = s.to_lowercase();
    if [
        "password",
        "passcode",
        "bearer ",
        "api key",
        "api_key",
        "api-key",
        "access token",
        "secret",
        "otp ",
        "private key",
        "verification code",
        "pin:",
        "token",
        "authorization",
        "passwd",
        "pwd=",
        "pin ",
        "one-time code",
        "sk-",
        "ghp_",
        "github_pat_",
        "xoxb-",
        "akia",
        "eyj",
    ]
    .iter()
    .any(|p| lower.contains(p))
    {
        return true;
    }
    let mut digits = 0;
    for c in s.chars() {
        if c.is_numeric() {
            digits += 1;
            if digits >= 6 {
                return true;
            }
        } else if c.is_alphabetic() {
            digits = 0
        }
    }
    s.split(|c: char| !(c.is_ascii_alphanumeric() || "_-/+=".contains(c))).any(|w| {
        w.len() >= 24 || (w.len() >= 12 && w.contains(|c: char| c.is_ascii_alphabetic()) && w.contains(|c: char| c.is_ascii_digit()))
    })
}
fn without_code(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('`') {
        out.push_str(&rest[..i]);
        out.push(' ');
        let ticks = rest[i..].bytes().take_while(|b| *b == b'`').count();
        let Some((_, tail)) = rest[i + ticks..].split_once(&rest[i..i + ticks]) else {
            return out;
        };
        rest = tail;
    }
    out.push_str(rest);
    out
}
pub fn clean(s: &str, max: usize) -> String {
    if max == 0 || s.len() > 65536 {
        return String::new();
    }
    let fenced = s.replace("~~~", "```");
    let plain = without_code(&fenced);
    let plain = plain
        .lines()
        .filter(|l| !l.starts_with("    ") && !l.starts_with('\t'))
        .collect::<Vec<_>>()
        .join(" ");
    let mut words = String::new();
    for word in plain.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        let url = [
            "://", "www.", "mailto:", ".com/", ".org/", ".net/", ".io/", ".in/", ".dev/", ".co/", ".app/",
        ]
        .into_iter()
        .any(|p| lower.contains(p))
            || [".com", ".org", ".net", ".io", ".in", ".dev", ".co", ".app"]
                .iter()
                .any(|end| lower.trim_end_matches(['.', ',', ')', '>']).ends_with(end));
        if url {
            if let Some((label, _)) = word.split_once("](") {
                words.push_str(label);
                words.push(' ')
            }
            words.push_str("link ");
        } else {
            words.push_str(word);
            words.push(' ')
        }
    }
    if suspicious(&words) {
        return String::new();
    }
    let mut out = String::new();
    for c in words.chars() {
        match c {
            '&' => out.push_str(" and "),
            '%' => out.push_str(" percent "),
            '+' => out.push_str(" plus "),
            '@' => out.push_str(" at "),
            '*'
            | '_'
            | '~'
            | '#'
            | '['
            | ']'
            | '<'
            | '>'
            | '|'
            | '\u{200d}'
            | '\u{fe0f}'
            | '\u{2600}'..='\u{27ff}'
            | '\u{1f000}'..='\u{1faff}' => out.push(' '),
            _ if c.is_control() => out.push(' '),
            _ => out.push(c),
        }
    }
    let text = out
        .split_whitespace()
        .filter(|w| !matches!(*w, "-" | "---" | "!"))
        .collect::<Vec<_>>()
        .join(" ");
    let Some((limit, _)) = text.char_indices().nth(max) else {
        return text;
    };
    let head = &text[..limit];
    for (i, c) in head.char_indices().rev() {
        if matches!(c, '.' | '!' | '?' | '।') && text[i + c.len_utf8()..].starts_with(char::is_whitespace) {
            return head[..i + c.len_utf8()].into();
        }
    }
    head.trim().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plain() {
        assert_eq!(
            clean("## **Meet** [Rahul](https://example.org) at 9:30 🎉 `cmd`", 240),
            "Meet Rahul link at 9:30"
        );
        assert_eq!(clean("A & B + 10% ```rust\nlet x=3;\n```", 240), "A and B plus 10 percent");
        assert_eq!(clean("Thanks. Another sentence.", 12), "Thanks.");
        assert_eq!(clean("éééé", 3), "ééé");
        assert_eq!(clean("Go https://site.org/path?q=abc", 240), "Go link");
    }
    #[test]
    fn sensitive() {
        for t in [
            "123456",
            "12-34 56",
            "sk-proj-abcdefgh",
            "ghp_random",
            "password: abc",
            "abcDEF123xyz",
            "okay. token=abc",
            "bearer KJDK",
            "९८७६५४",
        ] {
            assert_eq!(clean(t, 4), "", "{t}")
        }
    }
}
