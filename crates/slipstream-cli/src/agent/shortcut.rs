//! Small, anchored forms for local commands. A quoted payload belongs to
//! exactly one instruction. Never scan inside it for another action or app.

pub(super) enum Target<'a> {
    Current,
    App(&'a str),
    NewItem { notes: bool },
    Control,
}

pub(super) struct Entry<'a> {
    pub head: &'a str,
    pub target: Target<'a>,
    pub value: &'a str,
}

// Keep payload and original casing intact. Offsets into the ASCII-folded
// copy are also byte boundaries in the original UTF-8 string.
fn payload(s: &str) -> Option<&str> {
    let s = s.trim();
    let opening = s.chars().next()?;
    let end = match opening {
        '"' => '"',
        '\'' => '\'',
        '“' => '”',
        '‘' => '’',
        _ => {
            let low = s.to_ascii_lowercase();
            if low.contains(" and ") || low.contains(" then ") || s.contains(['"', '“', '”']) {
                return None;
            }
            return Some(s);
        }
    };
    let body = s[opening.len_utf8()..].strip_suffix(end)?;
    // A contraction or possessive may contain the same apostrophe as
    // the closing quote. A second quoted instruction must stay separate.
    for (i, _) in body.match_indices(end) {
        if !inner_apostrophe(body, i, end) {
            return None;
        }
    }
    (!body.trim().is_empty()).then_some(body)
}

pub(super) fn entry(prompt: &str) -> Option<Entry<'_>> {
    let input = prompt.trim();
    if input.chars().any(char::is_control) {
        return None;
    }
    let low = input.to_ascii_lowercase();
    for verb in ["type ", "write "] {
        if low.starts_with(verb) {
            let value = payload(&input[verb.len()..])?;
            return Some(Entry {
                head: "",
                target: Target::Current,
                value,
            });
        }
    }
    let (idx, marker) = [
        " and type ",
        " then type ",
        " and write ",
        " then write ",
        " saying ",
        " with text ",
    ]
    .into_iter()
    .filter_map(|m| low.find(m).map(|i| (i, m)))
    .min_by_key(|&(i, _)| i)?;
    let head = input[..idx].trim_end();
    let verb = low[..idx].trim_end();
    let value = payload(&input[idx + marker.len()..])?;
    let item = [
        "create a ",
        "open a ",
        "make a ",
        "create ",
        "open ",
        "make ",
    ]
    .into_iter()
    .find_map(|prefix| verb.strip_prefix(prefix))
    .unwrap_or(verb);
    let target = if matches!(item, "new note" | "new file" | "new document" | "cmd+n") {
        Target::NewItem {
            notes: item == "new note",
        }
    } else if matches!(marker, " saying " | " with text ")
        || verb.contains(" and ")
        || verb.contains(" then ")
    {
        return None;
    } else if let Some(name) = verb
        .strip_prefix("open ")
        .or_else(|| verb.strip_prefix("switch to "))
    {
        let app = head[head.len() - name.len()..].trim();
        if app.is_empty()
            || app.split_whitespace().count() > 3
            || app.split_whitespace().any(address_token)
            || app.contains(['"', '“', '”', '?', ';'])
        {
            return None;
        }
        Target::App(app)
    } else if let Some((action, label)) = verb.split_once(' ')
        && matches!(action, "click" | "press" | "tap" | "select")
        && payload(label).is_some()
    {
        Target::Control
    } else {
        return None;
    };
    Some(Entry {
        head,
        target,
        value,
    })
}

pub(crate) fn is_entry(prompt: &str) -> bool {
    entry(prompt).is_some()
}

// Mask before looking for app names or mission intent, even if the strict
// command grammar declines punctuation, a polite prefix or a longer request.
// Preserve word boundaries. An apostrophe within a word is text.
fn inner_apostrophe(s: &str, index: usize, ch: char) -> bool {
    matches!(ch, '\'' | '’')
        && s[..index].ends_with(char::is_alphanumeric)
        && s[index + ch.len_utf8()..].starts_with(char::is_alphanumeric)
}

pub(crate) fn unquoted(input: &str) -> std::borrow::Cow<'_, str> {
    let mut end = None;
    let mut output = String::new();
    let mut next = 0;
    for (i, ch) in input.char_indices() {
        if let Some(quote) = end {
            if ch == quote && !inner_apostrophe(input, i, ch) {
                end = None;
                next = i + ch.len_utf8();
            }
        } else {
            end = match ch {
                '"' => Some('"'),
                '“' => Some('”'),
                '‘' => Some('’'),
                '\'' if !input[..i].ends_with(char::is_alphanumeric) => Some('\''),
                _ => continue,
            };
            output.push_str(&input[next..i]);
            output.push(' ');
        }
    }
    if output.is_empty() {
        return input.into();
    }
    if end.is_none() {
        output.push_str(&input[next..]);
    }
    output.into()
}

impl Entry<'_> {
    pub(super) fn app_hint(&self) -> String {
        match self.target {
            Target::Current | Target::NewItem { notes: false } => String::new(),
            Target::NewItem { notes: true } => "Notes".into(),
            Target::App(name) => name.to_owned(),
            Target::Control => {
                // A label may itself be an app name. Only an explicit
                // location outside the label can change app selection.
                let plain = unquoted(self.head);
                let lower = plain.to_ascii_lowercase();
                lower
                    .rfind(" in ")
                    .map_or_else(String::new, |i| plain[i + 4..].trim().to_owned())
            }
        }
    }
}

// App inference must be independent of navigation acceptance. A rejected
// address, local path or mail address can still contain a real app name.
// Strip ordinary sentence punctuation before checking internal separators.
pub(super) fn address_token(word: &str) -> bool {
    word.trim_end_matches(['.', ',', ':', ';', '?', '!', '"', '”', '\'', '’', ')', ']'])
        .contains(['/', '\\', '@', '.', ':'])
}

pub(super) struct Navigation<'a> {
    pub browser: Option<&'static str>,
    pub url: &'a str,
}

pub(super) fn navigation(prompt: &str) -> Option<Navigation<'_>> {
    let input = prompt.trim();
    let low = input.to_ascii_lowercase();
    let (browser, rest) =
        if let Some((head, step)) = low.split_once(" and ").or_else(|| low.split_once(" then ")) {
            let name = ["open ", "launch ", "switch to ", "focus "]
                .into_iter()
                .find_map(|p| head.strip_prefix(p))?;
            let browser = match name {
                "chrome" | "google chrome" => "Google Chrome",
                "safari" => "Safari",
                "arc" => "Arc",
                _ => return None,
            };
            (Some(browser), step)
        } else {
            (None, low.as_str())
        };
    let tail = ["go to ", "navigate to ", "open url "]
        .into_iter()
        .find_map(|p| rest.strip_prefix(p))?;
    let url = input[input.len() - tail.len()..]
        .trim()
        .trim_end_matches('.');
    if url.is_empty()
        || url.contains(['"', '\'', '“', '”', '\\'])
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let address = url.to_ascii_lowercase();
    let bare = !address.starts_with("https://") && !address.starts_with("http://");
    let full = if bare {
        format!("https://{url}")
    } else {
        url.to_owned()
    };
    let raw_authority = full.split_once("://")?.1.split(['/', '?', '#']).next()?;
    if raw_authority.is_empty() || raw_authority.contains('@') || raw_authority.ends_with(':') {
        return None;
    }
    let parsed = reqwest::Url::parse(&full).ok()?;
    let host = parsed.host_str()?;
    if !matches!(parsed.scheme(), "https" | "http")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || host.starts_with('.')
        || (bare
            && ![".com", ".org", ".io", ".ai", ".dev", ".net"]
                .iter()
                .any(|suffix| host.ends_with(suffix)))
    {
        return None;
    }
    Some(Navigation { browser, url })
}
