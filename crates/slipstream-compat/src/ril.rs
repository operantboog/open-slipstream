//! FlashCUA Real-Time Interaction Language (RIL) parser and token-by-token
//! streaming action extractor.
//!
//! Supports both FlashCUA's compact bracketed commands (`«click!511,413»`,
//! `«type!"hello"»`, `«key!cmd,l»`, `«scroll!-5»`, `«done!"..."»`) and
//! Slipstream's native newline DSL (`click 511,413`, `type "hello"`, etc.),
//! emitting incremental `TypeDelta` chunks character-by-character as SSE tokens
//! arrive while holding incomplete escape sequences cleanly across chunk edges.

/// FlashCUA GBNF grammar for `/v1/chat/serialized` (`ninfer` `flashcua-live` branch).
/// Keeps repeated text inside a single character class so grammar-constrained
/// decoding runs at full GPU speed (`250–400+ tok/s` instead of per-char stalls).
pub const FLASHCUA_RIL_GBNF: &str = r#"root ::= "«" event "»"
event ::= click | place | area | scroll | press | keyup | words | end | "noop!"
click ::= ("click!" | "right!") (xy held?)?
place ::= ("double!" | "triple!" | "move!") xy held?
area ::= "drag!" xy "," xy held?
scroll ::= "scroll!" "-"? [0-9]{1,2} ("," xy)? held?
press ::= ("key!" | "keydown!") keys
keyup ::= "keyup!" keys?
words ::= "type!" "\"" ([^"\\«»\x00-\x1f] | "\\" (["\\/ntr] | "u" [0-9a-fA-F]{4})) rest | "answer!" string
end ::= ("done!" | "fail!") string?
xy ::= [0-9]{1,4} "," [0-9]{1,4}
held ::= ",(" keys ","? ")"
keys ::= key ("," key)*
key ::= [a-zA-Z_] [a-zA-Z0-9_]* | string
string ::= "\"" rest
rest ::= [^"\\«»\x00-\x1f]* ("\\" (["\\/ntr] | "u" [0-9a-fA-F]{4}) [^"\\«»\x00-\x1f]*)* "\""
"#;

/// Normalized command or terminal signal decoded from a single FlashCUA RIL event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RilOutcome {
    /// One or more Slipstream newline-DSL lines equivalent to this RIL event.
    DslLines(Vec<String>),
    /// Wait / observe with no desktop input (`«noop!»`, `«pause!»`, `«wait!»`).
    Noop,
    /// Model announced task completion (`«done!"..."»` or `«answer!"..."»`).
    Done(String),
    /// Model announced task failure or blocker (`«fail!"..."»`).
    Fail(String),
}

fn is_ril_open(c: char) -> bool {
    matches!(c, '«' | '「' | '『' | '《' | '〈')
}

fn is_ril_close(c: char) -> bool {
    matches!(c, '»' | '」' | '』' | '》' | '〉')
}

/// Maps a raw coordinate pair into Slipstream's `0..=1000` normalized grid.
/// When `pixel_frame` is `Some((w, h))`, scales pixel coordinates `(0..w, 0..h)`
/// into `0..=1000`; when `None`, assumes coordinates are already `0..=1000`.
fn normalize_xy(x: i32, y: i32, pixel_frame: Option<(u32, u32)>) -> (i32, i32) {
    if let Some((w, h)) = pixel_frame
        && w > 1
        && h > 1
    {
        let nx = ((x.clamp(0, w as i32) as f64 / (w as f64 - 1.0)) * 1000.0).round() as i32;
        let ny = ((y.clamp(0, h as i32) as f64 / (h as f64 - 1.0)) * 1000.0).round() as i32;
        return (nx.clamp(0, 1000), ny.clamp(0, 1000));
    }
    (x.clamp(0, 1000), y.clamp(0, 1000))
}

/// Unescapes a quoted JSON/RIL string literal (`"hello \"world\"\n"`).
/// Also accepts an unquoted fallback string trimmed of surrounding whitespace.
pub fn unescape_ril_string(raw: &str) -> String {
    let trimmed = raw.trim();
    let inner = if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        return trimmed.to_string();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('u') => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        if let Some(h) = chars.next() {
                            hex.push(h);
                        }
                    }
                    if let Ok(cp) = u32::from_str_radix(&hex, 16)
                        && let Some(ch) = char::from_u32(cp)
                    {
                        out.push(ch);
                    }
                }
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Escapes a string for Slipstream's `type "..."` / `text "..."` DSL line,
/// stripping raw non-whitespace ASCII control characters (`\u{0000}..=\u{001f}`).
fn escape_dsl_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Quote-aware comma splitter for RIL key lists (handles `«key!","»` and `«key!cmd,","»`).
fn split_ril_keys(raw: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut escaped = false;
    for c in raw.chars() {
        if in_quote {
            if escaped {
                escaped = false;
                cur.push(c);
            } else if c == '\\' {
                escaped = true;
                cur.push(c);
            } else if c == '"' {
                in_quote = false;
                cur.push(c);
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_quote = true;
            cur.push(c);
        } else if c == ',' {
            let token = unescape_ril_string(&cur);
            let norm = normalize_ril_key(&token);
            if !norm.is_empty() {
                parts.push(norm);
            }
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        let token = unescape_ril_string(&cur);
        let norm = normalize_ril_key(&token);
        if !norm.is_empty() {
            parts.push(norm);
        }
    }
    parts
}

fn is_modifier_only_key(k: &str) -> bool {
    matches!(k, "cmd" | "ctrl" | "alt" | "shift")
}

/// Strips an optional trailing modifier list `,(shift,cmd)` from coordinate args,
/// returning `(coords_part, held_keys)`.
fn split_held_modifiers(rest: &str) -> (&str, Vec<String>) {
    let trimmed = rest.trim();
    if let Some(idx) = trimmed.find(",(")
        && let Some(end) = trimmed[idx + 2..].rfind(')')
    {
        let held_raw = &trimmed[idx + 2..idx + 2 + end];
        let keys = split_ril_keys(held_raw);
        return (trimmed[..idx].trim(), keys);
    }
    (trimmed, Vec::new())
}

fn normalize_ril_key(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cmd" | "command" | "super" | "meta" | "win" => "cmd".into(),
        "ctrl" | "control" => "ctrl".into(),
        "alt" | "option" | "opt" => "alt".into(),
        "shift" => "shift".into(),
        "return" | "enter" => "enter".into(),
        "esc" | "escape" => "escape".into(),
        "backspace" | "delete" | "back_space" => "backspace".into(),
        "space" | " " => "space".into(),
        "tab" => "tab".into(),
        "up" | "arrowup" | "up_arrow" => "up".into(),
        "down" | "arrowdown" | "down_arrow" => "down".into(),
        "left" | "arrowleft" | "left_arrow" => "left".into(),
        "right" | "arrowright" | "right_arrow" => "right".into(),
        "pageup" | "page_up" => "pageup".into(),
        "pagedown" | "page_down" => "pagedown".into(),
        other => other.to_string(),
    }
}

fn parse_i32_pair(s: &str) -> Option<(i32, i32)> {
    let (a, b) = s.split_once(',')?;
    Some((a.trim().parse::<i32>().ok()?, b.trim().parse::<i32>().ok()?))
}

/// Parses a single FlashCUA RIL event (with or without outer `«...»` brackets)
/// into normalized Slipstream DSL lines or a terminal signal.
///
/// Returns `None` if `raw` does not look like a RIL event (`verb!...`).
pub fn parse_ril_event(raw: &str, pixel_frame: Option<(u32, u32)>) -> Option<RilOutcome> {
    let mut s = raw.trim();
    if let Some(first) = s.chars().next()
        && is_ril_open(first)
    {
        s = &s[first.len_utf8()..];
    }
    if let Some(last) = s.chars().next_back()
        && is_ril_close(last)
    {
        s = &s[..s.len() - last.len_utf8()];
    }
    let s = s.trim();
    let (verb_raw, args_raw) = s.split_once('!')?;
    let verb = verb_raw.trim().to_ascii_lowercase();
    if verb.is_empty() || !verb.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let args = args_raw.trim();

    let wrap_with_held = |held: &[String], core: Vec<String>| -> Vec<String> {
        if held.is_empty() {
            return core;
        }
        let mut out = Vec::with_capacity(held.len() * 2 + core.len());
        for k in held {
            out.push(format!("press {k}"));
        }
        out.extend(core);
        for k in held.iter().rev() {
            out.push(format!("release {k}"));
        }
        out
    };

    match verb.as_str() {
        "noop" | "pause" | "wait" | "clear" | "point" | "mark" | "arrow" | "note" => {
            Some(RilOutcome::Noop)
        }
        "done" | "answer" => Some(RilOutcome::Done(unescape_ril_string(args))),
        "fail" => Some(RilOutcome::Fail(unescape_ril_string(args))),
        "click" => {
            let (xy_part, held) = split_held_modifiers(args);
            let cmd = if xy_part.is_empty() {
                "click".to_string()
            } else {
                let (x, y) = parse_i32_pair(xy_part)?;
                let (nx, ny) = normalize_xy(x, y, pixel_frame);
                format!("click {nx},{ny}")
            };
            Some(RilOutcome::DslLines(wrap_with_held(&held, vec![cmd])))
        }
        "right" => {
            let (xy_part, held) = split_held_modifiers(args);
            let cmd = if xy_part.is_empty() {
                "right_click".to_string()
            } else {
                let (x, y) = parse_i32_pair(xy_part)?;
                let (nx, ny) = normalize_xy(x, y, pixel_frame);
                format!("right_click {nx},{ny}")
            };
            Some(RilOutcome::DslLines(wrap_with_held(&held, vec![cmd])))
        }
        "double" => {
            let (xy_part, held) = split_held_modifiers(args);
            let (x, y) = parse_i32_pair(xy_part)?;
            let (nx, ny) = normalize_xy(x, y, pixel_frame);
            Some(RilOutcome::DslLines(wrap_with_held(
                &held,
                vec![format!("double_click {nx},{ny}")],
            )))
        }
        "triple" => {
            let (xy_part, held) = split_held_modifiers(args);
            let (x, y) = parse_i32_pair(xy_part)?;
            let (nx, ny) = normalize_xy(x, y, pixel_frame);
            Some(RilOutcome::DslLines(wrap_with_held(
                &held,
                vec![format!("double_click {nx},{ny}"), format!("click {nx},{ny}")],
            )))
        }
        "move" => {
            let (xy_part, held) = split_held_modifiers(args);
            let (x, y) = parse_i32_pair(xy_part)?;
            let (nx, ny) = normalize_xy(x, y, pixel_frame);
            Some(RilOutcome::DslLines(wrap_with_held(
                &held,
                vec![format!("move {nx},{ny}")],
            )))
        }
        "drag" => {
            let (coords_part, held) = split_held_modifiers(args);
            let nums: Vec<i32> = coords_part
                .split(',')
                .filter_map(|p| p.trim().parse::<i32>().ok())
                .collect();
            if nums.len() != 4 {
                return None;
            }
            let (x1, y1) = normalize_xy(nums[0], nums[1], pixel_frame);
            let (x2, y2) = normalize_xy(nums[2], nums[3], pixel_frame);
            Some(RilOutcome::DslLines(wrap_with_held(
                &held,
                vec![format!("drag {x1},{y1} {x2},{y2}")],
            )))
        }
        "scroll" => {
            let (rest, held) = split_held_modifiers(args);
            let parts: Vec<&str> = rest.split(',').map(str::trim).collect();
            let dy = parts.first()?.parse::<i32>().ok()?;
            let mut cmds = Vec::new();
            if parts.len() >= 3
                && let (Ok(x), Ok(y)) = (parts[1].parse::<i32>(), parts[2].parse::<i32>())
            {
                let (nx, ny) = normalize_xy(x, y, pixel_frame);
                cmds.push(format!("move {nx},{ny}"));
            }
            cmds.push(format!("scroll {dy},0"));
            Some(RilOutcome::DslLines(wrap_with_held(&held, cmds)))
        }
        "type" => {
            let text = unescape_ril_string(args);
            if text.is_empty() {
                return Some(RilOutcome::Noop);
            }
            Some(RilOutcome::DslLines(vec![format!(
                "type {}",
                escape_dsl_string(&text)
            )]))
        }
        "key" => {
            let keys = split_ril_keys(args);
            if keys.is_empty() {
                return None;
            }
            if keys.len() == 1 && is_modifier_only_key(&keys[0]) {
                return Some(RilOutcome::DslLines(vec![
                    format!("press {}", keys[0]),
                    format!("release {}", keys[0]),
                ]));
            }
            let cmd = if keys.len() == 1 {
                format!("hotkey {}", keys[0])
            } else {
                format!("hotkey {}", keys.join("+"))
            };
            Some(RilOutcome::DslLines(vec![cmd]))
        }
        "keydown" => {
            let keys = split_ril_keys(args);
            if keys.is_empty() {
                return None;
            }
            Some(RilOutcome::DslLines(
                keys.into_iter().map(|k| format!("press {k}")).collect(),
            ))
        }
        "keyup" => {
            let keys = split_ril_keys(args);
            if keys.is_empty() {
                Some(RilOutcome::DslLines(vec!["release all".into()]))
            } else {
                Some(RilOutcome::DslLines(
                    keys.into_iter().map(|k| format!("release {k}")).collect(),
                ))
            }
        }
        "open_app" => {
            let app = unescape_ril_string(args);
            if app.is_empty() {
                // Preserve empty open_app so downstream validation fails closed identically to plain DSL.
                return Some(RilOutcome::DslLines(vec!["open_app".into()]));
            }
            Some(RilOutcome::DslLines(vec![format!(
                "open_app {}",
                escape_dsl_string(&app)
            )]))
        }
        _ => None,
    }
}

/// Extracts all bracketed FlashCUA RIL events (`«...»`, `「...」`, etc.) from a
/// model response, preserving strings that contain brackets inside quotes.
pub fn extract_ril_events(text: &str) -> Vec<String> {
    let mut events = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if !is_ril_open(c) {
            continue;
        }
        let mut buf = String::new();
        let mut in_quote = false;
        let mut escaped = false;
        let mut closed = false;
        for inner in chars.by_ref() {
            if in_quote {
                if escaped {
                    escaped = false;
                    buf.push(inner);
                } else if inner == '\\' {
                    escaped = true;
                    buf.push(inner);
                } else if inner == '"' {
                    in_quote = false;
                    buf.push(inner);
                } else {
                    buf.push(inner);
                }
            } else if inner == '"' {
                in_quote = true;
                buf.push(inner);
            } else if is_ril_close(inner) {
                closed = true;
                break;
            } else {
                buf.push(inner);
            }
        }
        if closed && !buf.trim().is_empty() {
            events.push(buf);
        }
    }
    events
}

/// Incremental action emitted mid-stream by [`StreamingActionExtractor`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamedAction {
    /// A non-typing Slipstream DSL command line ready to execute immediately.
    DslLine(String),
    /// Incremental characters streamed live from a `type "..."`, `text "..."`,
    /// or `«type!"..."»` command before the model finishes generating.
    TypeDelta(String),
    /// The active streaming `type` / `text` string finished closing cleanly.
    TypeEnd,
    /// Model signalled a wait/noop observation (`«noop!»`).
    Noop,
    /// Model signalled task completion (`«done!"..."»`).
    Done(String),
    /// Model signalled task failure (`«fail!"..."»`).
    Fail(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExtractorMode {
    LineStart,
    /// Reading a live quoted typing payload (`type "..."`, `text "..."`, or `«type!"..."»`).
    InLiveType { expect_ril_close: bool },
    /// Reading a non-typing FlashCUA `«...»` event until its closing bracket.
    InRilEvent,
    /// Reading an ordinary Slipstream newline-DSL line until `\n`.
    InPlainLine,
}

/// Token-by-token streaming extractor for FlashCUA RIL and Slipstream newline DSL.
///
/// Feed arbitrary SSE text chunks via [`push_chunk`](Self::push_chunk) and call
/// [`finish`](Self::finish) at EOF. Characters inside `type "..."`, `text "..."`,
/// and `«type!"..."»` are emitted immediately as [`StreamedAction::TypeDelta`],
/// while complete non-typing commands fire the instant their newline or `»` arrives.
pub struct StreamingActionExtractor {
    mode: ExtractorMode,
    buf: String,
    pixel_frame: Option<(u32, u32)>,
    // Escape buffer while inside `InLiveType`: None = normal, Some("") = saw `\`, Some("u12") = unicode escape.
    pending_escape: Option<String>,
    // Quote tracking while inside `InRilEvent`.
    ril_in_quote: bool,
    ril_escaped: bool,
    // Consumes trailing `»` after `«type!"..."` closes.
    swallow_ril_close: bool,
}

impl StreamingActionExtractor {
    pub fn new(pixel_frame: Option<(u32, u32)>) -> Self {
        Self {
            mode: ExtractorMode::LineStart,
            buf: String::new(),
            pixel_frame,
            pending_escape: None,
            ril_in_quote: false,
            ril_escaped: false,
            swallow_ril_close: false,
        }
    }

    pub fn push_chunk(&mut self, chunk: &str) -> Vec<StreamedAction> {
        let mut out = Vec::new();
        let mut live_type_batch = String::new();

        let flush_type_batch = |batch: &mut String, out: &mut Vec<StreamedAction>| {
            if !batch.is_empty() {
                out.push(StreamedAction::TypeDelta(std::mem::take(batch)));
            }
        };

        for c in chunk.chars() {
            if self.swallow_ril_close {
                if is_ril_close(c) || c == '\r' || c == '\n' {
                    self.swallow_ril_close = false;
                    continue;
                }
                if c.is_whitespace() {
                    continue;
                }
                self.swallow_ril_close = false;
            }

            match self.mode {
                ExtractorMode::LineStart => {
                    if c == '\r' || c == '\n' {
                        self.buf.clear();
                        continue;
                    }
                    if self.buf.is_empty() && c.is_whitespace() {
                        continue;
                    }
                    if self.buf.is_empty() && is_ril_open(c) {
                        self.mode = ExtractorMode::InRilEvent;
                        self.ril_in_quote = false;
                        self.ril_escaped = false;
                        continue;
                    }
                    self.buf.push(c);
                    // Detect `type "` or `text "` prefix as soon as the opening quote arrives.
                    let low = self.buf.to_ascii_lowercase();
                    if low == "type \"" || low == "text \"" {
                        self.buf.clear();
                        self.mode = ExtractorMode::InLiveType {
                            expect_ril_close: false,
                        };
                        self.pending_escape = None;
                    } else if self.buf.len() > 8
                        || (!"type \"".starts_with(&low) && !"text \"".starts_with(&low))
                    {
                        self.mode = ExtractorMode::InPlainLine;
                    }
                }
                ExtractorMode::InPlainLine => {
                    if c == '\n' {
                        let line = self.buf.trim().to_string();
                        self.buf.clear();
                        self.mode = ExtractorMode::LineStart;
                        self.emit_complete_line(&line, &mut out);
                    } else if c != '\r' {
                        self.buf.push(c);
                    }
                }
                ExtractorMode::InRilEvent => {
                    if !self.ril_in_quote {
                        if c == '\n' {
                            // Unclosed bracket on this line: abort cleanly so remaining lines still parse.
                            self.buf.clear();
                            self.mode = ExtractorMode::LineStart;
                        } else if is_ril_open(c) {
                            // Restart fresh on a new opening bracket instead of swallowing commands.
                            self.buf.clear();
                            self.ril_in_quote = false;
                            self.ril_escaped = false;
                        } else if c == '"' {
                            // Check if this is `type!"` -> switch immediately to live token typing!
                            if self.buf.trim().eq_ignore_ascii_case("type!") {
                                self.buf.clear();
                                self.mode = ExtractorMode::InLiveType {
                                    expect_ril_close: true,
                                };
                                self.pending_escape = None;
                                continue;
                            }
                            self.ril_in_quote = true;
                            self.buf.push(c);
                        } else if is_ril_close(c) {
                            let event = std::mem::take(&mut self.buf);
                            self.mode = ExtractorMode::LineStart;
                            self.emit_ril(&event, &mut out);
                        } else {
                            self.buf.push(c);
                        }
                    } else if self.ril_escaped {
                        self.ril_escaped = false;
                        self.buf.push(c);
                    } else if c == '\\' {
                        self.ril_escaped = true;
                        self.buf.push(c);
                    } else if c == '"' {
                        self.ril_in_quote = false;
                        self.buf.push(c);
                    } else {
                        self.buf.push(c);
                    }
                }
                ExtractorMode::InLiveType { expect_ril_close } => {
                    if let Some(mut esc) = self.pending_escape.take() {
                        if esc.is_empty() {
                            match c {
                                '"' => live_type_batch.push('"'),
                                '\\' => live_type_batch.push('\\'),
                                '/' => live_type_batch.push('/'),
                                'n' => live_type_batch.push('\n'),
                                'r' => live_type_batch.push('\r'),
                                't' => live_type_batch.push('\t'),
                                'u' => {
                                    esc.push('u');
                                    self.pending_escape = Some(esc);
                                }
                                other => {
                                    live_type_batch.push('\\');
                                    live_type_batch.push(other);
                                }
                            }
                        } else if c.is_ascii_hexdigit() {
                            // Collecting 4 ASCII hex digits after `\u` (ASCII-only so byte len == char len).
                            esc.push(c);
                            if esc.len() == 5 {
                                if let Ok(cp) = u32::from_str_radix(&esc[1..], 16)
                                    && let Some(ch) = char::from_u32(cp)
                                {
                                    live_type_batch.push(ch);
                                }
                            } else {
                                self.pending_escape = Some(esc);
                            }
                        } else {
                            // Malformed `\u` followed by non-hex (including `"` or multi-byte UTF-8):
                            // emit the literal prefix and handle `c` normally without wedging.
                            live_type_batch.push('\\');
                            live_type_batch.push_str(&esc);
                            if c == '"' {
                                flush_type_batch(&mut live_type_batch, &mut out);
                                out.push(StreamedAction::TypeEnd);
                                self.mode = ExtractorMode::LineStart;
                                self.swallow_ril_close = expect_ril_close;
                            } else if c == '\\' {
                                self.pending_escape = Some(String::new());
                            } else {
                                live_type_batch.push(c);
                            }
                        }
                    } else if c == '\\' {
                        self.pending_escape = Some(String::new());
                    } else if c == '"' {
                        flush_type_batch(&mut live_type_batch, &mut out);
                        out.push(StreamedAction::TypeEnd);
                        self.mode = ExtractorMode::LineStart;
                        self.swallow_ril_close = expect_ril_close;
                    } else {
                        live_type_batch.push(c);
                    }
                }
            }
        }

        flush_type_batch(&mut live_type_batch, &mut out);
        out
    }

    pub fn finish(&mut self) -> Vec<StreamedAction> {
        let mut out = Vec::new();
        match self.mode {
            ExtractorMode::InPlainLine | ExtractorMode::LineStart => {
                let line = self.buf.trim().to_string();
                self.buf.clear();
                self.mode = ExtractorMode::LineStart;
                if !line.is_empty() {
                    self.emit_complete_line(&line, &mut out);
                }
            }
            ExtractorMode::InLiveType { .. } => {
                // Truncated/unclosed typing string: do NOT emit `TypeEnd` so callers never treat it as complete.
                self.pending_escape = None;
                self.mode = ExtractorMode::LineStart;
            }
            ExtractorMode::InRilEvent => {
                let event = std::mem::take(&mut self.buf);
                self.mode = ExtractorMode::LineStart;
                if !event.trim().is_empty() {
                    self.emit_ril(&event, &mut out);
                }
            }
        }
        out
    }

    fn emit_complete_line(&self, line: &str, out: &mut Vec<StreamedAction>) {
        if line.is_empty() || line.starts_with("```") {
            return;
        }
        // Check for embedded bracketed RIL events on this line (e.g. `«click!511,413»`).
        let rils = extract_ril_events(line);
        if !rils.is_empty() {
            for ev in rils {
                self.emit_ril(&ev, out);
            }
            return;
        }
        // Also support unbracketed FlashCUA `verb!...` lines (e.g., `click!511,413`).
        if let Some(outcome) = parse_ril_event(line, self.pixel_frame) {
            self.push_outcome(outcome, out);
            return;
        }
        out.push(StreamedAction::DslLine(line.to_string()));
    }

    fn emit_ril(&self, event: &str, out: &mut Vec<StreamedAction>) {
        if let Some(outcome) = parse_ril_event(event, self.pixel_frame) {
            self.push_outcome(outcome, out);
        }
    }

    fn push_outcome(&self, outcome: RilOutcome, out: &mut Vec<StreamedAction>) {
        match outcome {
            RilOutcome::DslLines(lines) => {
                for l in lines {
                    out.push(StreamedAction::DslLine(l));
                }
            }
            RilOutcome::Noop => out.push(StreamedAction::Noop),
            RilOutcome::Done(msg) => out.push(StreamedAction::Done(msg)),
            RilOutcome::Fail(msg) => out.push(StreamedAction::Fail(msg)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flashcua_ril_commands_and_scales_pixel_coords() {
        assert_eq!(
            parse_ril_event("«click!511,413»", None),
            Some(RilOutcome::DslLines(vec!["click 511,413".into()]))
        );
        // 1280x736 pixel frame: (640, 368) -> roughly (500, 501)
        assert_eq!(
            parse_ril_event("«click!640,368»", Some((1280, 736))),
            Some(RilOutcome::DslLines(vec!["click 500,501".into()]))
        );
        assert_eq!(
            parse_ril_event("«right!200,300,(shift)»", None),
            Some(RilOutcome::DslLines(vec![
                "press shift".into(),
                "right_click 200,300".into(),
                "release shift".into(),
            ]))
        );
        assert_eq!(
            parse_ril_event("«drag!100,200,800,900»", None),
            Some(RilOutcome::DslLines(vec!["drag 100,200 800,900".into()]))
        );
        assert_eq!(
            parse_ril_event("«scroll!-5,500,500»", None),
            Some(RilOutcome::DslLines(vec![
                "move 500,500".into(),
                "scroll -5,0".into(),
            ]))
        );
        assert_eq!(
            parse_ril_event("«key!cmd,l»", None),
            Some(RilOutcome::DslLines(vec!["hotkey cmd+l".into()]))
        );
        assert_eq!(
            parse_ril_event("«type!\"hello \\\"world\\\"\\n\"»", None),
            Some(RilOutcome::DslLines(vec![
                "type \"hello \\\"world\\\"\\n\"".into()
            ]))
        );
        assert_eq!(parse_ril_event("«noop!»", None), Some(RilOutcome::Noop));
        assert_eq!(
            parse_ril_event("«done!\"All done\"»", None),
            Some(RilOutcome::Done("All done".into()))
        );
    }

    #[test]
    fn streams_type_deltas_token_by_token_across_split_escapes() {
        let mut ex = StreamingActionExtractor::new(None);
        let chunks = [
            "«click!250,400»",
            "«type!\"Hel",
            "lo \\",
            "\"world\\",
            "u0021\"»\n",
            "key!enter\n",
        ];
        let mut all = Vec::new();
        for ch in chunks {
            all.extend(ex.push_chunk(ch));
        }
        all.extend(ex.finish());
        assert_eq!(
            all,
            vec![
                StreamedAction::DslLine("click 250,400".into()),
                StreamedAction::TypeDelta("Hel".into()),
                StreamedAction::TypeDelta("lo ".into()),
                StreamedAction::TypeDelta("\"world".into()),
                StreamedAction::TypeDelta("!".into()),
                StreamedAction::TypeEnd,
                StreamedAction::DslLine("hotkey enter".into()),
            ]
        );
    }

    #[test]
    fn streams_native_slipstream_type_and_dsl_lines() {
        let mut ex = StreamingActionExtractor::new(None);
        let mut all = Vec::new();
        for ch in ["click 100,200\n", "type \"hi ", "there\"\n", "hotkey cmd+s\n"] {
            all.extend(ex.push_chunk(ch));
        }
        all.extend(ex.finish());
        assert_eq!(
            all,
            vec![
                StreamedAction::DslLine("click 100,200".into()),
                StreamedAction::TypeDelta("hi ".into()),
                StreamedAction::TypeDelta("there".into()),
                StreamedAction::TypeEnd,
                StreamedAction::DslLine("hotkey cmd+s".into()),
            ]
        );
    }

    #[test]
    fn malformed_unicode_escape_and_unclosed_streams_never_wedge() {
        let mut ex = StreamingActionExtractor::new(None);
        let mut all = ex.push_chunk("«type!\"hi \\u12🎉\"»«click!50,60»");
        all.extend(ex.finish());
        assert!(all.contains(&StreamedAction::TypeEnd));
        assert!(all.contains(&StreamedAction::DslLine("click 50,60".into())));

        // Unclosed live-type must NOT emit TypeEnd at EOF.
        let mut ex2 = StreamingActionExtractor::new(None);
        let mut all2 = ex2.push_chunk("«type!\"truncated");
        all2.extend(ex2.finish());
        assert!(!all2.contains(&StreamedAction::TypeEnd));

        // Quote-aware comma key and modifier-only key
        assert_eq!(
            parse_ril_event("«key!cmd,\",\"»", None),
            Some(RilOutcome::DslLines(vec!["hotkey cmd+,".into()]))
        );
        assert_eq!(
            parse_ril_event("«key!cmd»", None),
            Some(RilOutcome::DslLines(vec![
                "press cmd".into(),
                "release cmd".into(),
            ]))
        );
    }
}
