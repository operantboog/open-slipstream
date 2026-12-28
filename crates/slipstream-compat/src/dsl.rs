use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use thiserror::Error;

pub const MAX_EVENT_BYTES: usize = 65_536;
pub const MAX_INPUT_UTF8_BYTES: usize = 8_192;
pub const MAX_CANVASES: u8 = 32;
pub const NORM_MAX: i32 = 1_000;

#[derive(Debug, Error, PartialEq, Eq, Clone)]
pub enum DslError {
    #[error("Start each command on its own line.")]
    EmptyOrMultiCommand,
    #[error("Unknown command verb: {0}")]
    UnknownVerb(String),
    #[error("Use move X,Y [SPEED]. Omit SPEED to use the current preset.")]
    InvalidMoveSyntax,
    #[error("Mouse move must end within a display.")]
    OutOfDisplayBounds,
    #[error("Mouse move is too large. Use smaller steps.")]
    MoveTooLarge,
    #[error("Use release before confirm.")]
    HeldBeforeConfirm,
    #[error("Use release before text when any keys or modifiers are held.")]
    HeldBeforeText,
    #[error("Use release before a symbolic hotkey when keys or mouse buttons are held.")]
    HeldBeforeHotkey,
    #[error("Canvas index out of range (max 32 canvases).")]
    CanvasLimitExceeded,
    #[error("Skydive event exceeds 65,536 bytes.")]
    EventTooLarge,
    #[error("Input text exceeds 8,192 UTF-8 bytes.")]
    InputTextTooLong,
    #[error("Malformed arguments for {verb}: {detail}")]
    MalformedArgs { verb: String, detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CursorSpeed {
    Deliberate,
    #[default]
    Balanced,
    Fast,
}

impl CursorSpeed {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "deliberate" => Some(Self::Deliberate),
            "balanced" => Some(Self::Balanced),
            "fast" => Some(Self::Fast),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LabelStyle {
    LargeTitle,
    Title1,
    Headline,
    Body,
    Footnote,
}

impl LabelStyle {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "largetitle" => Some(Self::LargeTitle),
            "title1" => Some(Self::Title1),
            "headline" => Some(Self::Headline),
            "body" => Some(Self::Body),
            "footnote" => Some(Self::Footnote),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InkTool {
    Pen,
    Eraser,
    Selection,
    Append,
    Hold,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DrawModifiers {
    pub id: Option<String>,
    pub fill: Option<String>,
    pub stroke: Option<String>,
    pub width: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TargetSpec {
    NormPoint { x: i32, y: i32 },
    ElementRef { id: String },
    NamedTarget { label: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum DslCommand {
    Move {
        target: TargetSpec,
        speed: Option<CursorSpeed>,
    },
    Click {
        target: Option<TargetSpec>,
    },
    RightClick {
        target: Option<TargetSpec>,
    },
    DoubleClick {
        target: Option<TargetSpec>,
    },
    OpenApp {
        name: String,
    },
    PasteTsv {
        tsv: String,
    },
    Drag {
        from: (i32, i32),
        to: (i32, i32),
    },
    Scroll {
        dy: i32,
        dx: i32,
    },
    Press {
        key: String,
    },
    Release {
        key: Option<String>,
    },
    Hotkey {
        chord: String,
    },
    Text {
        value: String,
    },
    Type {
        value: String,
    },
    Sleep {
        ms: u64,
    },
    Wait {
        timestamp_ms: u64,
    },
    Confirm {
        timeout_ms: u64,
        point: (i32, i32),
        reason: Option<String>,
    },
    ConfirmCancel,
    Review,
    Stop,
    Hangup,
    Inspect,
    TaskActivate {
        id: String,
    },
    TaskDismiss {
        id: String,
    },
    TaskFinish {
        id: String,
        summary: Option<String>,
    },
    Canvas {
        index: u8,
    },
    CanvasList,
    Clear {
        canvas: Option<u8>,
    },
    Circle {
        center: (i32, i32),
        radius: u32,
        mods: DrawModifiers,
    },
    Line {
        from: (i32, i32),
        to: (i32, i32),
        mods: DrawModifiers,
    },
    Arc {
        center: (i32, i32),
        radius: u32,
        start_deg: i32,
        end_deg: i32,
        mods: DrawModifiers,
    },
    Polyline {
        points: Vec<(i32, i32)>,
        mods: DrawModifiers,
    },
    Box {
        origin: (i32, i32),
        size: (u32, u32),
        mods: DrawModifiers,
    },
    Platter {
        origin: (i32, i32),
        size: (u32, u32),
        text: String,
        mods: DrawModifiers,
    },
    Label {
        point: (i32, i32),
        style: LabelStyle,
        text: String,
        mods: DrawModifiers,
    },
    Ink {
        tool: InkTool,
    },
}

impl DslCommand {
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            Self::Click { .. }
                | Self::RightClick { .. }
                | Self::DoubleClick { .. }
                | Self::OpenApp { .. }
                | Self::PasteTsv { .. }
                | Self::Drag { .. }
                | Self::Scroll { .. }
                | Self::Press { .. }
                | Self::Hotkey { .. }
                | Self::Text { .. }
                | Self::Type { .. }
        )
    }

    pub fn is_guide_safe(&self) -> bool {
        matches!(
            self,
            Self::Canvas { .. }
                | Self::CanvasList
                | Self::Clear { .. }
                | Self::Circle { .. }
                | Self::Line { .. }
                | Self::Arc { .. }
                | Self::Polyline { .. }
                | Self::Box { .. }
                | Self::Platter { .. }
                | Self::Label { .. }
                | Self::Ink { .. }
                | Self::Inspect
                | Self::Review
                | Self::Sleep { .. }
                | Self::Wait { .. }
                | Self::Stop
                | Self::TaskFinish { .. }
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldInputState {
    pub keys: BTreeSet<String>,
    pub mouse_buttons: BTreeSet<String>,
    pub last_cursor: Option<(i32, i32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasedReport {
    pub message: String,
    pub released_keys: Vec<String>,
    pub released_buttons: Vec<String>,
}

impl HeldInputState {
    pub fn has_any(&self) -> bool {
        !self.keys.is_empty() || !self.mouse_buttons.is_empty()
    }

    pub fn release_all(&mut self) -> ReleasedReport {
        let released_keys: Vec<String> = self.keys.iter().cloned().collect();
        let released_buttons: Vec<String> = self.mouse_buttons.iter().cloned().collect();
        self.keys.clear();
        self.mouse_buttons.clear();
        ReleasedReport {
            message: "All held keys, modifiers, and mouse buttons were released.".to_string(),
            released_keys,
            released_buttons,
        }
    }

    pub fn held_summary(&self) -> String {
        if !self.has_any() {
            return "none".to_string();
        }
        let mut items: Vec<String> = self.keys.iter().cloned().collect();
        items.extend(self.mouse_buttons.iter().map(|b| format!("mouse:{b}")));
        items.join(", ")
    }
}

pub fn validate_envelope_size(bytes: &[u8]) -> Result<(), DslError> {
    if bytes.len() > MAX_EVENT_BYTES {
        Err(DslError::EventTooLarge)
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalChord {
    pub cmd: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: String,
}

pub fn canonicalize_chord_key_token(raw_key: &str) -> Option<String> {
    let low = raw_key.trim().to_ascii_lowercase();
    if low.len() == 1 {
        let ch = low.chars().next().unwrap();
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            return Some(low);
        }
    }
    match low.as_str() {
        "return" | "enter" => Some("enter".into()),
        "space" => Some("space".into()),
        "tab" => Some("tab".into()),
        "backspace" | "bksp" | "delete" | "del" => Some("backspace".into()),
        "forwarddelete" => Some("forwarddelete".into()),
        "esc" | "escape" => Some("escape".into()),
        "left" | "arrowleft" => Some("left".into()),
        "right" | "arrowright" => Some("right".into()),
        "down" | "arrowdown" => Some("down".into()),
        "up" | "arrowup" => Some("up".into()),
        "home" => Some("home".into()),
        "end" => Some("end".into()),
        "pageup" | "pgup" => Some("pageup".into()),
        "pagedown" | "pgdn" => Some("pagedown".into()),
        "=" | "equal" => Some("=".into()),
        "-" | "minus" => Some("-".into()),
        "[" | "bracketleft" => Some("[".into()),
        "]" | "bracketright" => Some("]".into()),
        "'" | "quote" => Some("'".into()),
        ";" | "semicolon" => Some(";".into()),
        "\\" | "backslash" => Some("\\".into()),
        "," | "comma" => Some(",".into()),
        "/" | "slash" => Some("/".into()),
        "." | "period" => Some(".".into()),
        "`" | "grave" => Some("`".into()),
        "f1" | "f2" | "f3" | "f4" | "f5" | "f6" | "f7" | "f8" | "f9" | "f10" | "f11" | "f12" => {
            Some(low)
        }
        _ => None,
    }
}

/// Shared, fail-closed hotkey/key chord parser (`P0-E`) used identically across
/// `IncrementalDslParser`, `SafetyGate`, `NoOpLoopBreaker`, and `MacOsBackend` so safety
/// evaluation and native event dispatch can NEVER disagree on which key or modifiers fire!
pub fn parse_canonical_chord(
    raw: &str,
    allow_modifier_or_mouse_only: bool,
) -> Result<CanonicalChord, DslError> {
    let verb = if allow_modifier_or_mouse_only {
        "press"
    } else {
        "hotkey"
    };
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err(DslError::MalformedArgs {
            verb: verb.into(),
            detail: "empty key or chord".into(),
        });
    }
    if allow_modifier_or_mouse_only {
        if trimmed.starts_with("mouse")
            || matches!(trimmed.as_str(), "middle" | "left_mouse" | "right_mouse")
        {
            if trimmed.contains(['+', '-']) {
                return Err(DslError::MalformedArgs {
                    verb: verb.into(),
                    detail: format!("invalid mouse button token '{raw}'"),
                });
            }
            return Ok(CanonicalChord {
                cmd: false,
                ctrl: false,
                alt: false,
                shift: false,
                key: trimmed,
            });
        }
        match trimmed.as_str() {
            "cmd" | "command" | "meta" | "super" | "primary" => {
                return Ok(CanonicalChord {
                    cmd: false,
                    ctrl: false,
                    alt: false,
                    shift: false,
                    key: "cmd".into(),
                });
            }
            "ctrl" | "control" => {
                return Ok(CanonicalChord {
                    cmd: false,
                    ctrl: false,
                    alt: false,
                    shift: false,
                    key: "ctrl".into(),
                });
            }
            "alt" | "opt" | "option" => {
                return Ok(CanonicalChord {
                    cmd: false,
                    ctrl: false,
                    alt: false,
                    shift: false,
                    key: "alt".into(),
                });
            }
            "shift" => {
                return Ok(CanonicalChord {
                    cmd: false,
                    ctrl: false,
                    alt: false,
                    shift: false,
                    key: "shift".into(),
                });
            }
            _ => {}
        }
    }

    if trimmed == "-" {
        return Ok(CanonicalChord {
            cmd: false,
            ctrl: false,
            alt: false,
            shift: false,
            key: "-".into(),
        });
    }

    // Split tokens while rejecting any empty segment (`cmd+`, `+enter`, `a++b`, `-enter`)
    // and permitting trailing `+-` or `--` ONLY when preceded strictly by non-empty modifier tokens!
    let tokens: Vec<&str> = if let Some(prefix) = trimmed
        .strip_suffix("+-")
        .or_else(|| trimmed.strip_suffix("--"))
    {
        if prefix.is_empty() {
            return Err(DslError::MalformedArgs {
                verb: verb.into(),
                detail: format!("invalid chord '{raw}'"),
            });
        }
        let mut parts: Vec<&str> = prefix.split(['+', '-']).collect();
        if parts.iter().any(|p| p.trim().is_empty()) {
            return Err(DslError::MalformedArgs {
                verb: verb.into(),
                detail: format!("empty separator segment in chord '{raw}'"),
            });
        }
        parts.push("-");
        parts
    } else {
        let parts: Vec<&str> = trimmed.split(['+', '-']).collect();
        if parts.iter().any(|p| p.trim().is_empty()) {
            return Err(DslError::MalformedArgs {
                verb: verb.into(),
                detail: format!("empty separator segment in chord '{raw}'"),
            });
        }
        parts
    };

    let mut cmd = false;
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut main_key: Option<String> = None;

    for (idx, raw_part) in tokens.iter().enumerate() {
        let part = raw_part.trim();
        let is_last = idx + 1 == tokens.len();
        match part {
            "cmd" | "command" | "meta" | "super" | "primary" if !is_last => cmd = true,
            "ctrl" | "control" if !is_last => ctrl = true,
            "alt" | "opt" | "option" if !is_last => alt = true,
            "shift" if !is_last => shift = true,
            other => {
                if !is_last || main_key.is_some() {
                    return Err(DslError::MalformedArgs {
                        verb: verb.into(),
                        detail: format!(
                            "invalid chord '{raw}': non-modifier token '{other}' before final key"
                        ),
                    });
                }
                let Some(canon_k) = canonicalize_chord_key_token(other) else {
                    return Err(DslError::MalformedArgs {
                        verb: verb.into(),
                        detail: format!("unrecognized key token '{other}' in '{raw}'"),
                    });
                };
                main_key = Some(canon_k);
            }
        }
    }

    let Some(key) = main_key else {
        return Err(DslError::MalformedArgs {
            verb: verb.into(),
            detail: format!("chord '{raw}' is missing a primary non-modifier key"),
        });
    };

    Ok(CanonicalChord {
        cmd,
        ctrl,
        alt,
        shift,
        key,
    })
}

pub struct IncrementalDslParser {
    buffer: String,
    pub held: HeldInputState,
    pub max_step_delta: f64,
}

impl Default for IncrementalDslParser {
    fn default() -> Self {
        Self {
            buffer: String::new(),
            held: HeldInputState::default(),
            max_step_delta: 950.0,
        }
    }
}

impl IncrementalDslParser {
    pub fn new(max_step_delta: f64) -> Self {
        Self {
            buffer: String::new(),
            held: HeldInputState::default(),
            max_step_delta,
        }
    }

    /// Streams arbitrary token chunks and dispatches every complete `\n`-terminated
    /// command line immediately without waiting for message completion.
    pub fn feed_chunk(&mut self, chunk: &str) -> Vec<Result<DslCommand, DslError>> {
        self.buffer.push_str(chunk);
        if self.buffer.len() > MAX_EVENT_BYTES && !self.buffer.contains('\n') {
            let err = validate_envelope_size(self.buffer.as_bytes()).unwrap_err();
            self.buffer.clear();
            return vec![Err(err)];
        }
        let mut out = Vec::new();
        while let Some(idx) = self.buffer.find('\n') {
            let raw_line: String = self.buffer.drain(..=idx).collect();
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("```") {
                continue;
            }
            out.push(self.parse_and_track_line(trimmed));
        }
        out
    }

    pub fn flush_trailing(&mut self) -> Option<Result<DslCommand, DslError>> {
        let trimmed = self.buffer.trim().to_string();
        self.buffer.clear();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("```") {
            None
        } else {
            Some(self.parse_and_track_line(&trimmed))
        }
    }

    pub fn reset_on_barge_in(&mut self) -> ReleasedReport {
        self.buffer.clear();
        self.held.release_all()
    }

    pub fn parse_and_track_line(&mut self, line: &str) -> Result<DslCommand, DslError> {
        validate_envelope_size(line.as_bytes())?;
        if line.contains('\n') {
            return Err(DslError::EmptyOrMultiCommand);
        }
        let tokens = tokenize_line(line)?;
        if tokens.is_empty() {
            return Err(DslError::EmptyOrMultiCommand);
        }
        let verb = tokens[0].to_ascii_lowercase();
        let args = &tokens[1..];

        let cmd = match verb.as_str() {
            "move" => {
                if args.is_empty() || args.len() > 2 {
                    return Err(DslError::InvalidMoveSyntax);
                }
                let target = parse_target(&args[0]).map_err(|_| DslError::InvalidMoveSyntax)?;
                if let TargetSpec::NormPoint { x, y } = target {
                    check_norm_bounds(x, y)?;
                    if let Some((lx, ly)) = self.held.last_cursor {
                        let dist = (((x - lx) as f64).powi(2) + ((y - ly) as f64).powi(2)).sqrt();
                        if dist > self.max_step_delta {
                            return Err(DslError::MoveTooLarge);
                        }
                    }
                    self.held.last_cursor = Some((x, y));
                }
                let speed = if args.len() == 2 {
                    Some(CursorSpeed::parse(&args[1]).ok_or(DslError::InvalidMoveSyntax)?)
                } else {
                    None
                };
                DslCommand::Move { target, speed }
            }
            "click" => {
                let target = if args.is_empty() {
                    None
                } else {
                    let t = parse_target(&args[0])?;
                    if let TargetSpec::NormPoint { x, y } = t {
                        check_norm_bounds(x, y)?;
                        self.held.last_cursor = Some((x, y));
                    }
                    Some(t)
                };
                DslCommand::Click { target }
            }
            "right_click" | "context_click" => {
                let target = if args.is_empty() {
                    None
                } else {
                    let t = parse_target(&args[0])?;
                    if let TargetSpec::NormPoint { x, y } = t {
                        check_norm_bounds(x, y)?;
                        self.held.last_cursor = Some((x, y));
                    }
                    Some(t)
                };
                DslCommand::RightClick { target }
            }
            "double_click" | "double" => {
                let target = if args.is_empty() {
                    None
                } else {
                    let t = parse_target(&args[0])?;
                    if let TargetSpec::NormPoint { x, y } = t {
                        check_norm_bounds(x, y)?;
                        self.held.last_cursor = Some((x, y));
                    }
                    Some(t)
                };
                DslCommand::DoubleClick { target }
            }
            "drag" => {
                if args.len() != 2 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected X1,Y1 X2,Y2".into(),
                    });
                }
                let from = parse_xy(&args[0])?;
                let to = parse_xy(&args[1])?;
                check_norm_bounds(from.0, from.1)?;
                check_norm_bounds(to.0, to.1)?;
                self.held.last_cursor = Some(to);
                DslCommand::Drag { from, to }
            }
            "scroll" => {
                if args.is_empty() {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected DY or DY,DX".into(),
                    });
                }
                let (dy, dx) = if args[0].contains(',') {
                    parse_xy(&args[0])?
                } else {
                    let dy: i32 = args[0].parse().map_err(|_| DslError::MalformedArgs {
                        verb: verb.clone(),
                        detail: "invalid scroll integer".into(),
                    })?;
                    let dx = if args.len() > 1 {
                        args[1].parse().unwrap_or(0)
                    } else {
                        0
                    };
                    (dy, dx)
                };
                DslCommand::Scroll { dy, dx }
            }
            "open_app" | "focus" => {
                if args.is_empty() {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected application name".into(),
                    });
                }
                DslCommand::OpenApp {
                    name: args.join(" "),
                }
            }
            "paste_tsv" => {
                if self.held.has_any() {
                    return Err(DslError::HeldBeforeHotkey);
                }
                if args.is_empty() {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected tab-separated payload".into(),
                    });
                }
                // `P0-K`: `tokenize_line` already performs single-pass escape decoding on quoted
                // strings (`\\` -> `\`, `\t` -> tab, `\n` -> LF, `\r` -> CR, `\"` -> `"`). Never
                // run a second `.replace("\\r", "\r")` / `.replace("\\t", "\t")` pass that would
                // corrupt literal backslashes such as `C:\reports` or `C:\tax\new`!
                let raw = args.join(" ");
                if raw.len() > MAX_INPUT_UTF8_BYTES {
                    return Err(DslError::InputTextTooLong);
                }
                DslCommand::PasteTsv { tsv: raw }
            }
            "press" => {
                if args.len() != 1 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected single key or mouse button".into(),
                    });
                }
                let k = args[0].to_ascii_lowercase();
                let _ = parse_canonical_chord(&k, true)?;
                if k.starts_with("mouse") || k == "middle" || k == "left_mouse" {
                    self.held.mouse_buttons.insert(k.clone());
                } else if matches!(
                    k.as_str(),
                    "shift"
                        | "cmd"
                        | "command"
                        | "meta"
                        | "super"
                        | "primary"
                        | "ctrl"
                        | "control"
                        | "alt"
                        | "opt"
                        | "option"
                ) {
                    self.held.keys.insert(k.clone());
                }
                DslCommand::Press { key: k }
            }
            "release" => {
                if args.is_empty() || args[0].eq_ignore_ascii_case("all") {
                    self.held.release_all();
                    DslCommand::Release { key: None }
                } else {
                    let k = args[0].to_ascii_lowercase();
                    match k.as_str() {
                        "cmd" | "command" | "meta" | "super" | "primary" => {
                            for alias in ["cmd", "command", "meta", "super", "primary"] {
                                self.held.keys.remove(alias);
                            }
                        }
                        "alt" | "opt" | "option" => {
                            for alias in ["alt", "opt", "option"] {
                                self.held.keys.remove(alias);
                            }
                        }
                        "ctrl" | "control" => {
                            for alias in ["ctrl", "control"] {
                                self.held.keys.remove(alias);
                            }
                        }
                        "mouse" | "mouse_left" | "left_mouse" | "mouse1" => {
                            for alias in ["mouse", "mouse_left", "left_mouse", "mouse1"] {
                                self.held.mouse_buttons.remove(alias);
                            }
                        }
                        _ => {
                            self.held.keys.remove(&k);
                            self.held.mouse_buttons.remove(&k);
                        }
                    }
                    DslCommand::Release { key: Some(k) }
                }
            }
            "hotkey" => {
                if self.held.has_any() {
                    return Err(DslError::HeldBeforeHotkey);
                }
                if args.len() != 1 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected chord such as primary+l".into(),
                    });
                }
                let chord_low = args[0].to_ascii_lowercase();
                let _ = parse_canonical_chord(&chord_low, false)?;
                DslCommand::Hotkey { chord: chord_low }
            }
            "text" | "type" => {
                if self.held.has_any() {
                    return Err(DslError::HeldBeforeText);
                }
                if args.is_empty() {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "missing string payload".into(),
                    });
                }
                let val = args.join(" ");
                if val.len() > MAX_INPUT_UTF8_BYTES {
                    return Err(DslError::InputTextTooLong);
                }
                if verb == "text" {
                    DslCommand::Text { value: val }
                } else {
                    DslCommand::Type { value: val }
                }
            }
            "sleep" => {
                let ms: u64 = args.first().and_then(|s| s.parse().ok()).ok_or_else(|| {
                    DslError::MalformedArgs {
                        verb,
                        detail: "expected milliseconds".into(),
                    }
                })?;
                DslCommand::Sleep { ms }
            }
            "wait" => {
                let timestamp_ms: u64 =
                    args.first().and_then(|s| s.parse().ok()).ok_or_else(|| {
                        DslError::MalformedArgs {
                            verb,
                            detail: "expected timestamp_ms".into(),
                        }
                    })?;
                DslCommand::Wait { timestamp_ms }
            }
            "confirm" => {
                if self.held.has_any() {
                    return Err(DslError::HeldBeforeConfirm);
                }
                if args.len() < 2 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected confirm MS X,Y [REASON]".into(),
                    });
                }
                let timeout_ms: u64 = args[0].parse().map_err(|_| DslError::MalformedArgs {
                    verb: verb.clone(),
                    detail: "invalid timeout_ms".into(),
                })?;
                let point = parse_xy(&args[1])?;
                check_norm_bounds(point.0, point.1)?;
                let reason = args.get(2).cloned();
                DslCommand::Confirm {
                    timeout_ms,
                    point,
                    reason,
                }
            }
            "confirm.cancel" => DslCommand::ConfirmCancel,
            "review" => DslCommand::Review,
            "stop" => {
                self.held.release_all();
                DslCommand::Stop
            }
            "hangup" => {
                self.held.release_all();
                DslCommand::Hangup
            }
            "inspect" => DslCommand::Inspect,
            "task.activate" => DslCommand::TaskActivate {
                id: args
                    .first()
                    .cloned()
                    .ok_or_else(|| DslError::MalformedArgs {
                        verb,
                        detail: "missing task id".into(),
                    })?,
            },
            "task.dismiss" => DslCommand::TaskDismiss {
                id: args
                    .first()
                    .cloned()
                    .ok_or_else(|| DslError::MalformedArgs {
                        verb,
                        detail: "missing task id".into(),
                    })?,
            },
            "task.finish" => DslCommand::TaskFinish {
                id: args
                    .first()
                    .cloned()
                    .ok_or_else(|| DslError::MalformedArgs {
                        verb,
                        detail: "missing task id".into(),
                    })?,
                summary: args.get(1).cloned(),
            },
            "canvas" => {
                let index: u8 = args.first().and_then(|s| s.parse().ok()).ok_or_else(|| {
                    DslError::MalformedArgs {
                        verb,
                        detail: "expected canvas index 0..31".into(),
                    }
                })?;
                if index >= MAX_CANVASES {
                    return Err(DslError::CanvasLimitExceeded);
                }
                DslCommand::Canvas { index }
            }
            "canvas.list" => DslCommand::CanvasList,
            "clear" => {
                let canvas = match args.first() {
                    Some(s) => {
                        let idx: u8 = s.parse().map_err(|_| DslError::CanvasLimitExceeded)?;
                        if idx >= MAX_CANVASES {
                            return Err(DslError::CanvasLimitExceeded);
                        }
                        Some(idx)
                    }
                    None => None,
                };
                DslCommand::Clear { canvas }
            }
            "circle" => {
                if args.len() < 2 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected circle X,Y R".into(),
                    });
                }
                let center = parse_xy(&args[0])?;
                check_norm_bounds(center.0, center.1)?;
                let radius: u32 = args[1].parse().map_err(|_| DslError::MalformedArgs {
                    verb: verb.clone(),
                    detail: "invalid radius".into(),
                })?;
                let mods = parse_draw_mods(&args[2..]);
                DslCommand::Circle {
                    center,
                    radius,
                    mods,
                }
            }
            "line" => {
                if args.len() < 2 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected line X1,Y1 X2,Y2".into(),
                    });
                }
                let from = parse_xy(&args[0])?;
                let to = parse_xy(&args[1])?;
                check_norm_bounds(from.0, from.1)?;
                check_norm_bounds(to.0, to.1)?;
                let mods = parse_draw_mods(&args[2..]);
                DslCommand::Line { from, to, mods }
            }
            "arc" => {
                if args.len() < 4 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected arc X,Y R A1 A2".into(),
                    });
                }
                let center = parse_xy(&args[0])?;
                check_norm_bounds(center.0, center.1)?;
                let radius: u32 = args[1].parse().unwrap_or(24);
                let start_deg: i32 = args[2].parse().unwrap_or(0);
                let end_deg: i32 = args[3].parse().unwrap_or(360);
                let mods = parse_draw_mods(&args[4..]);
                DslCommand::Arc {
                    center,
                    radius,
                    start_deg,
                    end_deg,
                    mods,
                }
            }
            "polyline" => {
                let mut points = Vec::new();
                let mut mod_start = args.len();
                for (i, a) in args.iter().enumerate() {
                    if a.contains(',') {
                        let p = parse_xy(a)?;
                        check_norm_bounds(p.0, p.1)?;
                        points.push(p);
                    } else {
                        mod_start = i;
                        break;
                    }
                }
                if points.len() < 2 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "polyline requires >= 2 points".into(),
                    });
                }
                DslCommand::Polyline {
                    points,
                    mods: parse_draw_mods(&args[mod_start..]),
                }
            }
            "box" => {
                if args.len() < 2 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected box X,Y W,H".into(),
                    });
                }
                let origin = parse_xy(&args[0])?;
                let wh = parse_xy(&args[1])?;
                check_norm_bounds(origin.0, origin.1)?;
                DslCommand::Box {
                    origin,
                    size: (wh.0.max(1) as u32, wh.1.max(1) as u32),
                    mods: parse_draw_mods(&args[2..]),
                }
            }
            "platter" => {
                if args.len() < 3 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected platter X,Y W,H \"TEXT\"".into(),
                    });
                }
                let origin = parse_xy(&args[0])?;
                let wh = parse_xy(&args[1])?;
                check_norm_bounds(origin.0, origin.1)?;
                DslCommand::Platter {
                    origin,
                    size: (wh.0.max(1) as u32, wh.1.max(1) as u32),
                    text: args[2].clone(),
                    mods: parse_draw_mods(&args[3..]),
                }
            }
            "label" => {
                if args.len() < 3 {
                    return Err(DslError::MalformedArgs {
                        verb,
                        detail: "expected label X,Y STYLE \"TEXT\"".into(),
                    });
                }
                let point = parse_xy(&args[0])?;
                check_norm_bounds(point.0, point.1)?;
                let style = LabelStyle::parse(&args[1]).unwrap_or(LabelStyle::Body);
                DslCommand::Label {
                    point,
                    style,
                    text: args[2].clone(),
                    mods: parse_draw_mods(&args[3..]),
                }
            }
            "pen" => DslCommand::Ink { tool: InkTool::Pen },
            "eraser" => DslCommand::Ink {
                tool: InkTool::Eraser,
            },
            "selection" => DslCommand::Ink {
                tool: InkTool::Selection,
            },
            "append" => DslCommand::Ink {
                tool: InkTool::Append,
            },
            "hold" => DslCommand::Ink {
                tool: InkTool::Hold,
            },
            other => return Err(DslError::UnknownVerb(other.to_string())),
        };
        Ok(cmd)
    }
}

fn check_norm_bounds(x: i32, y: i32) -> Result<(), DslError> {
    if (0..=NORM_MAX).contains(&x) && (0..=NORM_MAX).contains(&y) {
        Ok(())
    } else {
        Err(DslError::OutOfDisplayBounds)
    }
}

fn parse_xy(token: &str) -> Result<(i32, i32), DslError> {
    let (xs, ys) = token
        .split_once(',')
        .ok_or_else(|| DslError::MalformedArgs {
            verb: "coord".into(),
            detail: format!("expected X,Y got {token}"),
        })?;
    let x: i32 = xs.trim().parse().map_err(|_| DslError::MalformedArgs {
        verb: "coord".into(),
        detail: "invalid X".into(),
    })?;
    let y: i32 = ys.trim().parse().map_err(|_| DslError::MalformedArgs {
        verb: "coord".into(),
        detail: "invalid Y".into(),
    })?;
    Ok((x, y))
}

fn parse_target(token: &str) -> Result<TargetSpec, DslError> {
    if let Some(rest) = token.strip_prefix('@') {
        if rest.starts_with('e') && rest[1..].chars().all(|c| c.is_ascii_digit()) && rest.len() > 1
        {
            return Ok(TargetSpec::ElementRef {
                id: rest.to_string(),
            });
        }
        return Ok(TargetSpec::NamedTarget {
            label: rest.trim_matches('"').to_string(),
        });
    }
    let (x, y) = parse_xy(token)?;
    Ok(TargetSpec::NormPoint { x, y })
}

fn parse_draw_mods(tokens: &[String]) -> DrawModifiers {
    let mut mods = DrawModifiers::default();
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "id" if i + 1 < tokens.len() => {
                mods.id = Some(tokens[i + 1].clone());
                i += 2;
            }
            "fill" if i + 1 < tokens.len() => {
                mods.fill = Some(tokens[i + 1].clone());
                i += 2;
            }
            "stroke" if i + 1 < tokens.len() => {
                mods.stroke = Some(tokens[i + 1].clone());
                i += 2;
            }
            "width" if i + 1 < tokens.len() => {
                mods.width = tokens[i + 1].parse().ok();
                i += 2;
            }
            color if color.starts_with('#') => {
                mods.stroke = Some(color.to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }
    mods
}

fn tokenize_line(line: &str) -> Result<Vec<String>, DslError> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            match ch {
                't' => cur.push('\t'),
                'n' => cur.push('\n'),
                'r' => cur.push('\r'),
                other => cur.push(other),
            }
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            escaped = true;
            continue;
        }
        if ch == '"' {
            if !in_quotes && cur == "@" {
                // Keep @"target label" as @target label
                in_quotes = true;
                continue;
            }
            in_quotes = !in_quotes;
            continue;
        }
        if ch.is_whitespace() && !in_quotes {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if in_quotes {
        return Err(DslError::MalformedArgs {
            verb: "quote".into(),
            detail: "unterminated string quote".into(),
        });
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_newline_dispatch_fires_before_stream_ends() {
        let mut parser = IncrementalDslParser::new(900.0);
        let first = parser.feed_chunk("move 240,180 fast\ncli");
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0],
            Ok(DslCommand::Move {
                target: TargetSpec::NormPoint { x: 240, y: 180 },
                speed: Some(CursorSpeed::Fast)
            })
        );

        let second = parser.feed_chunk("ck\nhotkey primary+l\n");
        assert_eq!(second.len(), 2);
        assert_eq!(second[0], Ok(DslCommand::Click { target: None }));
        assert_eq!(
            second[1],
            Ok(DslCommand::Hotkey {
                chord: "primary+l".into()
            })
        );
    }

    #[test]
    fn binary_safety_invariants_require_release_before_confirm_text_and_hotkey() {
        let mut parser = IncrementalDslParser::default();
        assert!(parser.parse_and_track_line("press shift").is_ok());

        assert_eq!(
            parser.parse_and_track_line("confirm 5000 500,500 \"Send email\""),
            Err(DslError::HeldBeforeConfirm)
        );
        assert_eq!(
            parser.parse_and_track_line("text \"hello\""),
            Err(DslError::HeldBeforeText)
        );
        assert_eq!(
            parser.parse_and_track_line("hotkey primary+s"),
            Err(DslError::HeldBeforeHotkey)
        );

        assert!(parser.parse_and_track_line("release all").is_ok());
        assert!(
            parser
                .parse_and_track_line("confirm 5000 500,500 \"Send email\"")
                .is_ok()
        );

        // Ordinary non-modifier key taps (`press return`, `press tab`, `press left`) must NOT lock `held`
        assert!(parser.parse_and_track_line("press return").is_ok());
        assert!(parser.parse_and_track_line("text \"next line\"").is_ok());
        assert!(parser.parse_and_track_line("press tab").is_ok());
        assert!(parser.parse_and_track_line("hotkey primary+v").is_ok());
        assert_eq!(
            parser.parse_and_track_line("open_app \"System Settings\""),
            Ok(DslCommand::OpenApp {
                name: "System Settings".into()
            })
        );
        assert_eq!(
            parser.parse_and_track_line("right_click 320,440"),
            Ok(DslCommand::RightClick {
                target: Some(TargetSpec::NormPoint { x: 320, y: 440 })
            })
        );
    }

    #[test]
    fn bounds_step_delta_and_32_canvas_limits_enforced() {
        let mut parser = IncrementalDslParser::new(400.0);
        assert_eq!(
            parser.parse_and_track_line("move 1200,500"),
            Err(DslError::OutOfDisplayBounds)
        );
        assert!(parser.parse_and_track_line("move 100,100").is_ok());
        assert_eq!(
            parser.parse_and_track_line("move 900,900"),
            Err(DslError::MoveTooLarge)
        );
        assert!(parser.parse_and_track_line("canvas 31").is_ok());
        assert_eq!(
            parser.parse_and_track_line("canvas 32"),
            Err(DslError::CanvasLimitExceeded)
        );
    }

    #[test]
    fn element_refs_and_overlay_primitives_parse_cleanly() {
        let mut parser = IncrementalDslParser::default();
        assert_eq!(
            parser.parse_and_track_line("click @e14"),
            Ok(DslCommand::Click {
                target: Some(TargetSpec::ElementRef { id: "e14".into() })
            })
        );
        assert_eq!(
            parser.parse_and_track_line("click @\"Apply Changes\""),
            Ok(DslCommand::Click {
                target: Some(TargetSpec::NamedTarget {
                    label: "Apply Changes".into()
                })
            })
        );
        let lbl = parser
            .parse_and_track_line(
                "label 420,310 headline \"Tap Export\" id step1 stroke #3E63DD width 2",
            )
            .unwrap();
        assert!(lbl.is_guide_safe());
        assert!(!lbl.is_mutating());
    }
}
