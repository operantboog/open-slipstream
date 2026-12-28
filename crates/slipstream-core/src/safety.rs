use crate::platform::{AxElement, VerifiedSquare, WindowSummary};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use slipstream_compat::{DslCommand, TargetSpec};
use std::sync::OnceLock;

fn private_label_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(@|://|www\.|(?:\d[ -]?){6,}|[A-Za-z0-9+/=_-]{28,}|\b(?:sk-|gh[pousr]_|xox[baprs]-)|\b(?:bearer|otp|password|passcode|passphrase|secret|api[ _-]?key|verification code)\b)",
        )
        .expect("valid private label regex")
    })
}

fn always_confirm_destructive_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(delet(?:e|es|ing)|remov(?:e|es|ing)|eras(?:e|es|ing)|discard(?:s|ing)?|empty\s+trash|permanently|rm\s+-rf|drop\s+table|format|destroy\s+(?:droplet|server|cluster|volume)|rebuild\s+(?:droplet|server)|resize\s+(?:droplet|server)|power\s+off|reboot\s+(?:droplet|server)|restart\s+(?:droplet|server)|deploy\s+production|buy(?:s|ing)?|purchas(?:e|es|ing)|pay(?:s|ing|ments?)?|checkout|place\s+order|confirm\s+order|complete\s+order|submit\s+order|authorize\s+payment|confirm\s+payment|charge(?:s|ing)?|(?:update|change|edit|submit|confirm|save)\s+billing|billing\s+(?:submit|confirm|update|save|card|details)|pay\s+bill|wire|transfer|send\s+money|passwords?|credentials?|api\s+keys?|cancel\s+subscription)\b",
        )
        .expect("valid always-confirm destructive regex")
    })
}

fn messaging_submission_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(re-?send(?:s|ing)?|send(?:s|ing)?|submit(?:s|ting)?|publish(?:es|ing)?)\b",
        )
        .expect("valid messaging submission regex")
    })
}

fn shell_destructive_text_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?mi)((?:^|[\r\n;&|`])[ \t]*(?:sudo[ \t]+)?(?:rm|unlink|shred)\s+\S+|\bfind\b[^\r\n]*\s-delete\b|\bdrop\s+(?:table|database|schema)\b|\btruncate\s+table\b|\bmkfs\b|\bdiskutil\s+erase|\bdd\s+[^\r\n]*\bof=/dev/|\bgit\s+(?:reset\s+--hard|clean\s+-[a-z]*f|push\s+(?:-[^\s]+\s+)*(?:-f|--force))\b)",
        )
        .expect("valid shell destructive regex")
    })
}

fn safe_cancel_button_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(cancel|no|not now|close|back|dismiss|never mind|keep)$")
            .expect("valid cancel regex")
    })
}

fn strict_secret_only_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)((?:\d[ -]?){6,}|[A-Za-z0-9+/=_-]{28,}|\b(?:sk-|gh[pousr]_|xox[baprs]-)|\b(?:bearer|otp|password|passcode|passphrase|secret|api[ _-]?key|verification code)\b)",
        )
        .expect("valid strict secret regex")
    })
}

/// Canonical, idempotent recipient/entity normalizer shared between `mission_ledger` SQLite
/// deduplication and SHA-256 recipient authorization digests (`P0-C`), stripping arbitrary nested
/// whitespace and wrapping punctuation until fixed-point so `"alice@example.com"`,
/// `"< <ALICE@example.com> >."`, and `"( \"alice@example.com\" )"` produce the exact same key.
pub fn normalize_entity_claim_key(key: &str) -> String {
    let is_wrap_punct = |c: char| {
        matches!(
            c,
            '"' | '\''
                | '('
                | ')'
                | '['
                | ']'
                | '<'
                | '>'
                | '{'
                | '}'
                | ','
                | ';'
                | ':'
                | '!'
                | '?'
                | '.'
        )
    };
    let mut cur = key;
    loop {
        let trimmed = cur.trim().trim_matches(is_wrap_punct);
        let next = if trimmed
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("mailto:"))
        {
            trimmed[7..].trim().trim_matches(is_wrap_punct)
        } else {
            trimmed
        };
        if next.len() == cur.len() {
            return cur.to_ascii_lowercase();
        }
        cur = next;
    }
}

/// Computes a deterministic 16-hex-character SHA-256 digest of a normalized recipient/entity key
/// so local safety & ledger claim checks can verify recipient identity without retaining raw PII.
pub fn hash_entity_claim_key(key: &str) -> String {
    let norm = normalize_entity_claim_key(key);
    let mut hasher = Sha256::new();
    hasher.update(b"slipstream-entity:");
    hasher.update(norm.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Extracts ALL distinct recipient entity digests (`#ent=<16hex>` tags and `local@domain` emails)
/// appearing anywhere in `raw` (`P0-D`) so multi-recipient controls (`Alice and Bob`) can never
/// satisfy a single-recipient claim!
pub fn extract_all_recipient_entity_digests(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = raw;
    while let Some((_, after)) = rest.split_once("#ent=") {
        let hex: String = after
            .chars()
            .take_while(|c| c.is_ascii_hexdigit())
            .collect();
        if hex.len() == 16 {
            let low = hex.to_ascii_lowercase();
            if !out.contains(&low) {
                out.push(low);
            }
            rest = &after[16..];
        } else {
            rest = after;
        }
    }
    for word in raw.split_whitespace() {
        let cleaned = normalize_entity_claim_key(word);
        let without_hash = cleaned.split('#').next().unwrap_or(&cleaned);
        if let Some((local, domain)) = without_hash.split_once('@')
            && !local.is_empty()
            && !domain.is_empty()
            && domain.contains('.')
        {
            let d = hash_entity_claim_key(without_hash);
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecipientDestinationAnalysis {
    pub destination_digests: Vec<String>,
    pub multi_recipient: bool,
    pub has_unresolved_destination: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecipientHeaderKind {
    Destination,
    CopyMulti,
    ExplicitSingleSender,
    ExplicitNonDestinationProse,
    UnclassifiedHeader,
}

fn classify_recipient_leading_header(line: &str) -> Option<(RecipientHeaderKind, &str)> {
    let trimmed = line
        .trim_start()
        .trim_start_matches(['•', '*', '>'])
        .trim_start();
    let (before_colon, after_colon) = trimmed.split_once(':')?;
    let raw_key = before_colon.trim();
    if raw_key.is_empty() || raw_key.len() > 32 || raw_key.contains('@') || raw_key.contains('/') {
        return None;
    }
    if !raw_key
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        || !raw_key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '\t' | '-' | '_'))
    {
        return None;
    }
    let words: Vec<String> = raw_key
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_'))
        .filter(|w| !w.is_empty())
        .map(|w| w.to_ascii_lowercase())
        .collect();
    if words.is_empty() || words.len() > 5 {
        return None;
    }
    let norm_key = words.join(" ");
    if matches!(norm_key.as_str(), "http" | "https" | "mailto") {
        return None;
    }
    let has_copy_tok = words.iter().any(|w| {
        matches!(
            w.as_str(),
            "cc" | "bcc" | "copy" | "copies" | "blind" | "also" | "additional" | "extra" | "other"
        )
    });
    let has_dest_tok = words.iter().any(|w| {
        matches!(
            w.as_str(),
            "to" | "recipient"
                | "recipients"
                | "destination"
                | "destinations"
                | "deliver"
                | "notify"
                | "forward"
        )
    });
    let kind = if has_copy_tok {
        RecipientHeaderKind::CopyMulti
    } else {
        match norm_key.as_str() {
            "to" | "recipient" | "recipients" | "send to" | "email to" | "deliver to"
            | "message to" | "dm to" | "inmail to" | "outreach to" | "reply to" | "send email"
            | "send message" | "send dm" | "send inmail" | "send outreach" => {
                RecipientHeaderKind::Destination
            }
            "from" | "sender" | "author" | "account" | "mailbox" | "inbox" | "workspace"
            | "signed in as" | "logged in as" | "sent from" | "send from" | "sending from"
            | "send as" | "sending as" => RecipientHeaderKind::ExplicitSingleSender,
            "subject" | "re" | "fwd" | "fw" | "topic" | "title" | "date" | "sent" | "time"
            | "status" | "priority" | "importance" | "folder" | "label" | "labels" | "tag"
            | "tags" | "size" | "attachment" | "attachments" | "draft" | "note" | "notes"
            | "shortcut" | "action" | "mode" | "format" => {
                RecipientHeaderKind::ExplicitNonDestinationProse
            }
            _ if has_dest_tok => RecipientHeaderKind::Destination,
            _ => RecipientHeaderKind::UnclassifiedHeader,
        }
    };
    Some((kind, after_colon))
}

fn strip_internal_ax_metadata_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    let bytes = raw.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let tail = &raw[i..];
            if let Some(after_ent) = tail.strip_prefix("#ent=") {
                let hex_len = after_ent
                    .bytes()
                    .take_while(|b| b.is_ascii_hexdigit())
                    .count();
                if hex_len == 16 {
                    i += 5 + 16;
                    continue;
                }
            }
            if tail.starts_with("#multi_recip=1") {
                i += "#multi_recip=1".len();
                continue;
            }
            if tail.starts_with("#ambig_recip=1") {
                i += "#ambig_recip=1".len();
                continue;
            }
            if let Some(after_risk) = tail.strip_prefix("#risk=") {
                let tag_len = after_risk
                    .bytes()
                    .take_while(|b| b.is_ascii_lowercase() || *b == b'_')
                    .count();
                if tag_len > 0 {
                    i += 6 + tag_len;
                    continue;
                }
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_inline_whitespace_header_start(
    rhs: &str,
    in_prose_header: bool,
    multi_ws_or_tab: bool,
) -> bool {
    let Some((hk, _after_colon)) = classify_recipient_leading_header(rhs) else {
        return false;
    };
    let Some((before_colon, _)) = rhs.split_once(':') else {
        return false;
    };
    let key_low = before_colon.trim().to_ascii_lowercase();
    if matches!(key_low.as_str(), "re" | "fwd" | "fw") {
        return false;
    }
    match hk {
        RecipientHeaderKind::Destination
        | RecipientHeaderKind::CopyMulti
        | RecipientHeaderKind::ExplicitSingleSender => true,
        RecipientHeaderKind::ExplicitNonDestinationProse
        | RecipientHeaderKind::UnclassifiedHeader => !in_prose_header || multi_ws_or_tab,
    }
}

fn find_inline_whitespace_header_split(cur: &str) -> Option<(usize, usize)> {
    if !cur.contains(':') {
        return None;
    }
    let in_prose_header = matches!(
        classify_recipient_leading_header(cur),
        Some((RecipientHeaderKind::ExplicitNonDestinationProse, _))
    );
    let mut prev_was_ws = false;
    let mut ws_start = 0usize;
    let mut saw_tab_or_multi_ws = false;
    let mut ws_char_count = 0usize;
    for (idx, ch) in cur.char_indices() {
        if ch.is_whitespace() && ch != '\n' && ch != '\r' {
            if !prev_was_ws {
                ws_start = idx;
                prev_was_ws = true;
                ws_char_count = 1;
                saw_tab_or_multi_ws = ch == '\t';
            } else {
                ws_char_count += 1;
                if ch == '\t' || ws_char_count >= 2 {
                    saw_tab_or_multi_ws = true;
                }
            }
        } else {
            if prev_was_ws
                && ws_start > 0
                && is_inline_whitespace_header_start(
                    &cur[idx..],
                    in_prose_header,
                    saw_tab_or_multi_ws,
                )
            {
                return Some((ws_start, idx - ws_start));
            }
            prev_was_ws = false;
            ws_char_count = 0;
            saw_tab_or_multi_ws = false;
        }
    }
    None
}

fn split_inline_header_transitions(line: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    for pipe_chunk in line.split('|') {
        let mut cur = pipe_chunk;
        loop {
            let mut best_split: Option<(usize, usize)> = None;
            for sep in [";", " — ", " – ", " - "] {
                let mut search_from = 0usize;
                while let Some(rel) = cur[search_from..].find(sep) {
                    let pos = search_from + rel;
                    let rhs = &cur[pos + sep.len()..];
                    if classify_recipient_leading_header(rhs).is_some() {
                        if best_split.is_none_or(|(bp, _)| pos < bp) {
                            best_split = Some((pos, sep.len()));
                        }
                        break;
                    }
                    search_from = pos + sep.len();
                }
            }
            if let Some((ws_pos, ws_len)) = find_inline_whitespace_header_split(cur)
                && best_split.is_none_or(|(bp, _)| ws_pos < bp)
            {
                best_split = Some((ws_pos, ws_len));
            }
            if let Some((pos, sep_len)) = best_split {
                parts.push(cur[..pos].to_string());
                cur = &cur[pos + sep_len..];
            } else {
                parts.push(cur.to_string());
                break;
            }
        }
    }
    parts
}

fn normalize_horizontal_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        if c != '\n' && c != '\r' && c.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    out
}

fn is_benign_parenthesized_comment(inner: &str) -> bool {
    if inner.contains('@')
        || inner.contains("[redacted-sensitive-label]")
        || inner.contains(':')
        || inner.contains(',')
        || inner.contains(';')
        || inner.contains('，')
        || inner.contains('、')
        || inner.contains('；')
        || inner.contains('&')
        || inner.contains('+')
        || inner.contains("抄送")
        || inner.contains("密送")
        || inner.contains("收件人")
        || inner.contains("同时发送")
        || inner.contains("另送")
        || inner.contains("转发给")
        || inner.contains("以及")
        || inner.contains('和')
        || inner.contains('与')
    {
        return false;
    }
    !inner
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .any(|w| {
            matches!(
                w.to_ascii_lowercase().as_str(),
                "cc" | "bcc"
                    | "cc'd"
                    | "ccd"
                    | "bcc'd"
                    | "bccd"
                    | "to"
                    | "copy"
                    | "copies"
                    | "copied"
                    | "copying"
                    | "blind"
                    | "also"
                    | "additional"
                    | "extra"
                    | "other"
                    | "recipient"
                    | "recipients"
                    | "addressee"
                    | "addressees"
                    | "notify"
                    | "forward"
                    | "deliver"
                    | "send"
                    | "resend"
                    | "mail"
                    | "email"
                    | "e-mail"
                    | "message"
                    | "contact"
                    | "reach"
                    | "ping"
                    | "reply"
                    | "respond"
                    | "share"
                    | "invite"
                    | "alert"
                    | "loop"
                    | "text"
                    | "chat"
                    | "slack"
                    | "post"
                    | "submit"
                    | "dispatch"
                    | "inform"
                    | "tell"
                    | "ask"
                    | "pass"
                    | "please"
                    | "kindly"
                    | "dm"
                    | "inmail"
                    | "in-mail"
                    | "outreach"
                    | "out-reach"
                    | "route"
                    | "write"
                    | "add"
                    | "include"
                    | "including"
                    | "and"
                    | "or"
                    | "plus"
                    | "with"
            )
        })
}

fn matching_close_bracket(open: char) -> Option<char> {
    match open {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}

fn unwrap_non_benign_brackets(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut chars = s.char_indices().peekable();
    while let Some((open_idx, ch)) = chars.next() {
        if let Some(expected_close) = matching_close_bracket(ch) {
            let mut depth = 1usize;
            let mut close_opt = None;
            for (idx, c2) in chars.by_ref() {
                if c2 == ch {
                    depth += 1;
                } else if c2 == expected_close {
                    depth -= 1;
                    if depth == 0 {
                        close_opt = Some(idx);
                        break;
                    }
                }
            }
            if let Some(close_idx) = close_opt {
                let inner = &s[open_idx + ch.len_utf8()..close_idx];
                if is_benign_parenthesized_comment(inner) {
                    out.push(ch);
                    out.push_str(inner);
                    out.push(expected_close);
                } else {
                    out.push_str(" ; ");
                    out.push_str(inner);
                    out.push_str(" ; ");
                }
            } else {
                // Unclosed bracket: preserve tail without hiding it inside comment-stripping!
                out.push(' ');
                out.push_str(&s[open_idx + ch.len_utf8()..]);
                break;
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn clean_directive_token(tok: &str) -> String {
    tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-' && c != '_')
        .to_ascii_lowercase()
}

fn token_looks_like_address(tok: &str) -> bool {
    tok.contains('@') || tok.contains("[redacted-sensitive-label]")
}

fn clause_has_explicit_copy_or_extra_recipient_directive(s: &str, is_sender_field: bool) -> bool {
    let low = s.to_ascii_lowercase();
    if low.contains("carbon copy")
        || low.contains("blind carbon copy")
        || s.contains("抄送")
        || s.contains("密送")
        || s.contains("收件人")
        || s.contains("同时发送")
        || s.contains("另送")
        || s.contains("转发给")
    {
        return true;
    }
    for (sub_idx, sub) in s.split([';', ',', '|', '，', '；', '、']).enumerate() {
        let trimmed = sub.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((hk, _)) = classify_recipient_leading_header(trimmed)
            && matches!(
                hk,
                RecipientHeaderKind::CopyMulti | RecipientHeaderKind::Destination
            )
        {
            return true;
        }
        let raw_tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if raw_tokens.is_empty() {
            continue;
        }
        let clean_tokens: Vec<String> = raw_tokens
            .iter()
            .map(|t| clean_directive_token(t))
            .collect();
        let has_person_after = |idx: usize| -> bool {
            raw_tokens
                .iter()
                .skip(idx + 1)
                .any(|t| has_recipient_person_char(t) || token_looks_like_address(t))
        };
        let has_address_after = |idx: usize| -> bool {
            raw_tokens
                .iter()
                .skip(idx + 1)
                .any(|t| token_looks_like_address(t))
        };

        // Subclause-leading colonless delivery/recipient directives (including unwrapped `[...]`, `(...)`, `{...}`).
        let lead = clean_tokens[0].as_str();
        if matches!(
            lead,
            "to" | "recipient" | "recipients" | "notify" | "include" | "including" | "plus"
        ) && (has_address_after(0)
            || (matches!(lead, "recipient" | "recipients" | "notify") && has_person_after(0))
            || ((sub_idx > 0 || is_sender_field) && has_person_after(0)))
        {
            return true;
        }
        if sub_idx > 0 || is_sender_field {
            let lead_raw = raw_tokens[0];
            let lead_is_plus_or_amp = matches!(lead_raw, "+" | "&") && has_person_after(0);
            let lead_attached_plus_or_amp = (lead_raw.starts_with('+')
                || lead_raw.starts_with('&'))
                && (has_recipient_person_char(&lead_raw[1..])
                    || token_looks_like_address(&lead_raw[1..]));
            let lead_attached_cjk_conj = lead_raw
                .strip_prefix("以及")
                .or_else(|| lead_raw.strip_prefix('和'))
                .or_else(|| lead_raw.strip_prefix('与'))
                .is_some_and(|rest| {
                    has_recipient_person_char(rest) || token_looks_like_address(rest)
                });
            if lead_is_plus_or_amp
                || lead_attached_plus_or_amp
                || lead_attached_cjk_conj
                || (matches!(
                    lead,
                    "also"
                        | "copy"
                        | "copied"
                        | "copies"
                        | "with"
                        | "extra"
                        | "additional"
                        | "and"
                        | "or"
                        | "plus"
                        | "以及"
                        | "和"
                        | "与"
                ) && has_person_after(0))
            {
                return true;
            }
        }
        if matches!(
            lead,
            "send"
                | "deliver"
                | "forward"
                | "email"
                | "message"
                | "dm"
                | "inmail"
                | "outreach"
                | "route"
                | "write"
                | "add"
        ) && clean_tokens.get(1).map(String::as_str) == Some("to")
            && has_person_after(1)
        {
            return true;
        }

        // Full token-stream scan across the entire subclause so inline `From: sender@corp.com cc 李雷`,
        // `Subject: Update [please send to bob@example.com]`, and `Subject: Update [please copy 李雷]`
        // are detected at ANY token index inside a normalized subclause (`P0-D`).
        for i in 0..clean_tokens.len() {
            let w = clean_tokens[i].as_str();
            let raw_w = raw_tokens[i];
            if let Some((lhs, rhs)) = raw_w.split_once([':', '=']) {
                let lhs_clean = clean_directive_token(lhs);
                if matches!(
                    lhs_clean.as_str(),
                    "cc" | "bcc"
                        | "copy"
                        | "to"
                        | "recipient"
                        | "recipients"
                        | "addressee"
                        | "addressees"
                ) && (has_recipient_person_char(rhs)
                    || token_looks_like_address(rhs)
                    || has_person_after(i))
                {
                    return true;
                }
            }
            if matches!(
                w,
                "cc" | "bcc" | "cc'd" | "ccd" | "bcc'd" | "bccd" | "ccing" | "bccing" | "copying"
            ) && has_person_after(i)
            {
                return true;
            }
            let is_unicode_dash = |c: char| {
                matches!(
                    c,
                    '-' | '\u{2010}'
                        | '\u{2011}'
                        | '\u{2012}'
                        | '\u{2013}'
                        | '\u{2014}'
                        | '\u{2015}'
                        | '\u{2212}'
                        | '\u{FE58}'
                        | '\u{FE63}'
                        | '\u{FF0D}'
                )
            };
            if w.split(is_unicode_dash).any(|part| {
                matches!(
                    part,
                    "copy"
                        | "copied"
                        | "copies"
                        | "notify"
                        | "recipient"
                        | "recipients"
                        | "addressee"
                        | "addressees"
                        | "cc"
                        | "bcc"
                )
            }) && has_person_after(i)
            {
                return true;
            }
            if w == "also" && (has_address_after(i) || (is_sender_field && has_person_after(i))) {
                return true;
            }
            if w == "to" && has_address_after(i) {
                return true;
            }
            let w_dehyph: String = w.chars().filter(|&c| !is_unicode_dash(c)).collect();
            if matches!(
                w_dehyph.as_str(),
                "send"
                    | "resend"
                    | "redirect"
                    | "transfer"
                    | "delegate"
                    | "escalate"
                    | "assign"
                    | "deliver"
                    | "forward"
                    | "mail"
                    | "email"
                    | "message"
                    | "contact"
                    | "reach"
                    | "ping"
                    | "reply"
                    | "respond"
                    | "share"
                    | "invite"
                    | "alert"
                    | "loop"
                    | "text"
                    | "chat"
                    | "slack"
                    | "post"
                    | "submit"
                    | "dispatch"
                    | "inform"
                    | "tell"
                    | "ask"
                    | "pass"
                    | "please"
                    | "kindly"
                    | "dm"
                    | "inmail"
                    | "outreach"
                    | "route"
                    | "write"
                    | "add"
            ) && (has_address_after(i)
                || clean_tokens[i + 1..]
                    .iter()
                    .enumerate()
                    .any(|(off, tok)| tok == "to" && has_person_after(i + 1 + off)))
            {
                return true;
            }
            if let Some(next_w) = clean_tokens.get(i + 1).map(String::as_str) {
                let two_word_directive = (matches!(
                    w,
                    "send"
                        | "deliver"
                        | "forward"
                        | "email"
                        | "message"
                        | "dm"
                        | "inmail"
                        | "outreach"
                        | "route"
                        | "write"
                        | "add"
                ) && next_w == "to")
                    || (w == "also"
                        && matches!(
                            next_w,
                            "to" | "cc"
                                | "bcc"
                                | "email"
                                | "send"
                                | "message"
                                | "dm"
                                | "inmail"
                                | "outreach"
                                | "route"
                                | "write"
                                | "add"
                                | "notify"
                                | "copy"
                                | "include"
                                | "including"
                                | "forward"
                                | "deliver"
                                | "recipient"
                                | "recipients"
                                | "addressee"
                                | "addressees"
                        ))
                    || (matches!(w, "copy" | "copied" | "copies") && next_w == "to")
                    || (matches!(w, "additional" | "extra" | "other" | "secondary")
                        && matches!(
                            next_w,
                            "recipient" | "recipients" | "addressee" | "addressees" | "to"
                        ))
                    || (matches!(w, "and" | "plus" | "with")
                        && matches!(next_w, "cc" | "bcc" | "to" | "also"));
                if two_word_directive && has_person_after(i + 1) {
                    return true;
                }
            }
        }
    }
    false
}

fn strip_parenthesized_comments(s: &str) -> String {
    let unwrapped = unwrap_non_benign_brackets(s);
    let mut out = String::with_capacity(unwrapped.len());
    let mut depth = 0usize;
    for c in unwrapped.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn has_recipient_person_char(s: &str) -> bool {
    s.chars().any(|c| c.is_alphabetic() || c == '@')
}

/// Quote-aware, script-independent recipient list splitter (`P0-D`, `SPEC.md:32`):
/// normalizes all Unicode horizontal whitespace (`\u{00A0}` NBSP, `\u{202F}`, `\u{2009}`, `\u{3000}`)
/// and splits destination phrases across ASCII & full-width punctuation (`,`, `;`, `，`, `、`, `；`),
/// symbolic conjunctions (` & `, ` + `), word-boundary `and`/`or`, and CJK conjunctions (`以及`, `和`, `与`).
fn split_recipient_subslots(val: &str) -> Vec<String> {
    let norm = normalize_horizontal_ws(val.trim());
    if norm.is_empty() {
        return Vec::new();
    }
    let mut stage1: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in norm.chars() {
        if c == '"' {
            in_quotes = !in_quotes;
            cur.push(c);
            continue;
        }
        if !in_quotes && matches!(c, ',' | ';' | '，' | '、' | '；') {
            if !cur.trim().is_empty() {
                stage1.push(cur.trim().to_string());
            }
            cur.clear();
            continue;
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        stage1.push(cur.trim().to_string());
    }

    let mut out: Vec<String> = Vec::new();
    for item in stage1 {
        if item.contains('"') {
            out.push(item);
            continue;
        }
        let mut work = item;
        for cjk_conj in ["以及", "和", "与"] {
            if let Some((l, r)) = work.split_once(cjk_conj)
                && has_recipient_person_char(l)
                && has_recipient_person_char(r)
            {
                work = format!("{} , {}", l.trim(), r.trim());
            }
        }
        let words: Vec<&str> = work.split(' ').filter(|w| !w.is_empty()).collect();
        let mut sub_words: Vec<&str> = Vec::new();
        for w in words {
            if matches!(w, "&" | "+" | ",")
                || w.eq_ignore_ascii_case("and")
                || w.eq_ignore_ascii_case("or")
            {
                let joined = sub_words.join(" ");
                if !joined.trim().is_empty() {
                    out.push(joined);
                }
                sub_words.clear();
            } else {
                sub_words.push(w);
            }
        }
        let tail = sub_words.join(" ");
        if !tail.trim().is_empty() {
            out.push(tail);
        }
    }
    out
}

fn value_contains_multiple_recipient_slots(val: &str) -> bool {
    let subslots = split_recipient_subslots(val);
    subslots
        .iter()
        .filter(|s| has_recipient_person_char(s))
        .count()
        >= 2
}

/// Evaluates recipient destination evidence affirmatively across RFC-unfolded headers and
/// UI clauses (`P0-D`, `SPEC.md:32`):
/// 1. Unfolds multi-line continuations (`"To:\n Bob Smith"`, `"To:\nBob Smith"`, `"Cc:\n Team"`).
/// 2. Requires affirmative destination evidence (`To:` / `Recipient:` / `Send ... to <addr>` /
///    leading imperative `Email <addr>` / `Message <addr>` outside non-destination headers).
/// 3. Rejects all non-destination headers (`Subject: Contact alice@example.com`, `From:`, `Sender:`,
///    `Account:`, `Reply-To:`, `Email:` account property) and sender/exclusion prepositions (`as`, `by`, `from`, `not`).
/// 4. Fails closed (`destination_digests = []` and `multi_recipient = true` when >1 destination slots exist)
///    whenever any destination slot is unresolved (`"To: Bob Smith"`) or multiple destination/CC/BCC slots exist.
///
/// Evaluates raw accessibility text (never honoring embedded `#ent=` tags inside untrusted UI text
/// and never truncating ordinary `#` characters such as `"Issue #42\nCc: Bob Smith"`) (`P0-D`).
pub fn analyze_raw_ax_recipient_evidence(raw_ax: &str) -> RecipientDestinationAnalysis {
    analyze_recipient_destination_evidence_inner(raw_ax, false, None, true)
}

pub fn analyze_recipient_destination_evidence(raw: &str) -> RecipientDestinationAnalysis {
    analyze_recipient_destination_evidence_inner(raw, true, None, false)
}

fn analyze_recipient_destination_evidence_inner(
    raw: &str,
    honor_internal_tags: bool,
    verified_redacted_digest: Option<&str>,
    strict_ui_control_slot: bool,
) -> RecipientDestinationAnalysis {
    let is_excluded_governor = |w: &str| {
        matches!(
            w,
            "from"
                | "as"
                | "by"
                | "not"
                | "sender"
                | "author"
                | "account"
                | "mailbox"
                | "inbox"
                | "cc"
                | "bcc"
                | "reply-to"
                | "replyto"
                | "subject"
                | "via"
                | "signed"
                | "logged"
                | "except"
                | "excluding"
                | "without"
                | "skip"
                | "ignore"
        )
    };
    let is_affirmative_preposition =
        |w: &str| matches!(w, "to" | "for" | "recipient" | "recipients");
    let is_direct_object_comm_verb = |w: &str| {
        matches!(
            w,
            "email" | "message" | "dm" | "inmail" | "outreach" | "contact"
        )
    };

    let mut explicit_ent_digests: Vec<String> = Vec::new();
    let mut multi_recipient = false;
    let mut has_unresolved_destination = false;
    if honor_internal_tags {
        let mut rest = raw;
        while let Some((_, after)) = rest.split_once("#ent=") {
            let hex: String = after
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect();
            if hex.len() == 16 {
                let low = hex.to_ascii_lowercase();
                if !explicit_ent_digests.contains(&low) {
                    explicit_ent_digests.push(low);
                }
                rest = &after[16..];
            } else {
                rest = after;
            }
        }
        multi_recipient = raw.contains("#multi_recip=1");
        has_unresolved_destination = raw.contains("#ambig_recip=1");
    }

    let cleaned_text = if honor_internal_tags {
        strip_internal_ax_metadata_tags(raw)
    } else {
        raw.to_string()
    };
    let unwrapped_text = unwrap_non_benign_brackets(&cleaned_text);
    let without_hash = unwrapped_text.as_str();
    let mut segments: Vec<(Option<RecipientHeaderKind>, String)> = Vec::new();
    for phys_line in without_hash.lines() {
        let has_leading_indent = phys_line
            .chars()
            .next()
            .is_some_and(|c| c.is_whitespace() && c != '\n' && c != '\r');
        let sub_parts = split_inline_header_transitions(phys_line);
        for (sub_idx, part) in sub_parts.into_iter().enumerate() {
            if part.trim().is_empty() {
                continue;
            }
            if let Some((hk, after_colon)) = classify_recipient_leading_header(&part) {
                segments.push((Some(hk), after_colon.trim().to_string()));
                continue;
            }
            if sub_idx == 0
                && let Some((prev_hk, prev_val)) = segments.last_mut()
                && prev_hk.is_some()
                && (has_leading_indent || prev_val.trim().is_empty())
            {
                if !prev_val.is_empty() {
                    prev_val.push(' ');
                }
                prev_val.push_str(part.trim());
                continue;
            }
            segments.push((None, part.trim().to_string()));
        }
    }

    let resolve_word_digest = |word: &str| -> Option<String> {
        if let Some(vd) = verified_redacted_digest
            && word.trim_matches(|c: char| {
                matches!(
                    c,
                    '"' | '\'' | '(' | ')' | '<' | '>' | ',' | ';' | ':' | '!' | '?' | '.'
                )
            }) == "[redacted-sensitive-label]"
        {
            return Some(vd.to_string());
        }
        let cleaned_addr = normalize_entity_claim_key(word);
        if let Some((local, domain)) = cleaned_addr.split_once('@')
            && !local.is_empty()
            && !domain.is_empty()
            && domain.contains('.')
        {
            Some(hash_entity_claim_key(&cleaned_addr))
        } else {
            None
        }
    };

    let mut parsed_digests: Vec<String> = Vec::new();
    let mut classified_non_dest_digests: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    let mut unclassified_digests: Vec<String> = Vec::new();
    let mut populated_dest_slots = 0usize;
    let mut carry_unconsumed_exclusion = false;
    let mut prev_segment_was_affirmative_dest = false;
    let mut prev_segment_was_dest_header = false;

    for (hk_opt, val) in segments {
        match hk_opt {
            Some(RecipientHeaderKind::CopyMulti) => {
                multi_recipient = true;
                has_unresolved_destination = true;
                carry_unconsumed_exclusion = false;
                prev_segment_was_affirmative_dest = false;
                prev_segment_was_dest_header = false;
            }
            Some(RecipientHeaderKind::ExplicitSingleSender) => {
                let has_explicit_copy =
                    clause_has_explicit_copy_or_extra_recipient_directive(&val, true)
                        || value_contains_multiple_recipient_slots(&val);
                let non_empty_subclauses: Vec<&str> = val
                    .split([';', ','])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let has_extra_person_clause = non_empty_subclauses.len() > 1
                    && non_empty_subclauses[1..]
                        .iter()
                        .any(|c| has_recipient_person_char(c));
                if has_explicit_copy || has_extra_person_clause {
                    multi_recipient = true;
                    has_unresolved_destination = true;
                }
                let mut sender_addrs = 0usize;
                let first_clause = non_empty_subclauses
                    .first()
                    .copied()
                    .unwrap_or(val.as_str());
                for word in first_clause.split_whitespace() {
                    if let Some(d) = resolve_word_digest(word) {
                        sender_addrs += 1;
                        if sender_addrs == 1 && !has_explicit_copy {
                            classified_non_dest_digests.insert(d);
                        } else {
                            if !unclassified_digests.contains(&d) {
                                unclassified_digests.push(d);
                            }
                            has_unresolved_destination = true;
                        }
                    }
                }
                for extra_clause in non_empty_subclauses.iter().skip(1) {
                    for word in extra_clause.split_whitespace() {
                        if let Some(d) = resolve_word_digest(word) {
                            if !unclassified_digests.contains(&d) {
                                unclassified_digests.push(d);
                            }
                            has_unresolved_destination = true;
                        }
                    }
                }
                carry_unconsumed_exclusion = false;
                prev_segment_was_affirmative_dest = false;
                prev_segment_was_dest_header = false;
            }
            Some(RecipientHeaderKind::ExplicitNonDestinationProse) => {
                if clause_has_explicit_copy_or_extra_recipient_directive(&val, false) {
                    multi_recipient = true;
                    has_unresolved_destination = true;
                    for word in val.split_whitespace() {
                        if let Some(d) = resolve_word_digest(word)
                            && !unclassified_digests.contains(&d)
                        {
                            unclassified_digests.push(d);
                        }
                    }
                } else {
                    for word in val.split_whitespace() {
                        if let Some(d) = resolve_word_digest(word) {
                            classified_non_dest_digests.insert(d);
                        }
                    }
                }
                carry_unconsumed_exclusion = false;
                prev_segment_was_affirmative_dest = false;
                prev_segment_was_dest_header = false;
            }
            Some(RecipientHeaderKind::UnclassifiedHeader) => {
                let mut saw_addr_or_person = false;
                for word in val.split_whitespace() {
                    if let Some(d) = resolve_word_digest(word) {
                        saw_addr_or_person = true;
                        if !unclassified_digests.contains(&d) {
                            unclassified_digests.push(d);
                        }
                    }
                }
                if val.contains('@')
                    || val.contains("[redacted-sensitive-label]")
                    || has_recipient_person_char(&val)
                {
                    saw_addr_or_person = true;
                }
                if saw_addr_or_person {
                    has_unresolved_destination = true;
                }
                carry_unconsumed_exclusion = false;
                prev_segment_was_affirmative_dest = false;
                prev_segment_was_dest_header = false;
            }
            Some(RecipientHeaderKind::Destination) => {
                carry_unconsumed_exclusion = false;
                prev_segment_was_affirmative_dest = true;
                prev_segment_was_dest_header = true;
                let norm_val = normalize_horizontal_ws(&val.replace(['—', '–'], " "));
                let trimmed_val = norm_val.trim();
                if trimmed_val.is_empty() {
                    has_unresolved_destination = true;
                    continue;
                }
                let subslots = split_recipient_subslots(trimmed_val);
                if subslots.is_empty() {
                    has_unresolved_destination = true;
                    continue;
                }
                populated_dest_slots += subslots.len();
                if populated_dest_slots > 1 || subslots.len() > 1 {
                    multi_recipient = true;
                }
                let mut slot_digests = 0usize;
                for sub in &subslots {
                    let sub_no_comment = strip_parenthesized_comments(sub);
                    let mut sub_digests = 0usize;
                    let mut in_inline_excl = false;
                    let mut saw_angle_addr = false;
                    let mut addr_word_idx: Option<usize> = None;
                    let sub_words: Vec<&str> = sub_no_comment.split_whitespace().collect();
                    for (w_idx, &word) in sub_words.iter().enumerate() {
                        let clean_tok = word
                            .trim_matches(|c: char| !c.is_alphanumeric() && c != '-')
                            .to_ascii_lowercase();
                        if matches!(clean_tok.as_str(), "cc" | "bcc") {
                            multi_recipient = true;
                            has_unresolved_destination = true;
                            in_inline_excl = true;
                        } else if is_excluded_governor(clean_tok.as_str()) {
                            in_inline_excl = true;
                        }
                        if let Some(d) = resolve_word_digest(word) {
                            if in_inline_excl {
                                if !matches!(clean_tok.as_str(), "cc" | "bcc") {
                                    classified_non_dest_digests.insert(d);
                                }
                            } else {
                                sub_digests += 1;
                                slot_digests += 1;
                                if word.contains('<') || word.contains('>') {
                                    saw_angle_addr = true;
                                }
                                addr_word_idx = Some(w_idx);
                                if !parsed_digests.contains(&d) {
                                    parsed_digests.push(d);
                                }
                            }
                        }
                    }
                    if sub_digests == 0 {
                        if has_recipient_person_char(&sub_no_comment)
                            || sub_no_comment.chars().any(char::is_numeric)
                        {
                            has_unresolved_destination = true;
                        }
                    } else if sub_digests > 1 {
                        multi_recipient = true;
                    } else if let Some(a_idx) = addr_word_idx {
                        let extra_after = sub_words[a_idx + 1..]
                            .iter()
                            .any(|w| w.chars().any(char::is_alphabetic));
                        let extra_before_bare = !saw_angle_addr
                            && sub_words[..a_idx]
                                .iter()
                                .any(|w| w.chars().any(char::is_alphabetic));
                        if extra_after || extra_before_bare {
                            multi_recipient = true;
                            has_unresolved_destination = true;
                        }
                    }
                }
                if slot_digests == 0 {
                    has_unresolved_destination = true;
                } else if slot_digests > 1 {
                    multi_recipient = true;
                }
            }
            None => {
                let norm = normalize_horizontal_ws(&val.replace(['—', '–'], " "));
                let words: Vec<&str> = norm.split_whitespace().collect();
                if words.is_empty() {
                    continue;
                }
                let first_clean = words[0]
                    .trim_matches(|c: char| !c.is_alphanumeric() && c != '-')
                    .to_ascii_lowercase();
                let clause_starts_send_verb = matches!(
                    first_clean.as_str(),
                    "send" | "deliver" | "compose" | "reply"
                );
                let clause_starts_direct_comm = is_direct_object_comm_verb(first_clean.as_str());

                let mut in_excl = carry_unconsumed_exclusion;
                let mut introduced_excl = false;
                let mut consumed_excl_addr = false;
                let mut in_affirmative_dest = !in_excl && clause_starts_direct_comm;
                let mut dest_tail_start_idx: Option<usize> =
                    if in_affirmative_dest { Some(1) } else { None };
                let mut dest_tail_end_idx: Option<usize> = None;
                let mut slot_digests = 0usize;
                let mut prev_clean = String::new();

                for (idx, &word) in words.iter().enumerate() {
                    let clean_tok = word
                        .trim_matches(|c: char| !c.is_alphanumeric() && c != '-')
                        .to_ascii_lowercase();
                    if matches!(clean_tok.as_str(), "cc" | "bcc") {
                        multi_recipient = true;
                        has_unresolved_destination = true;
                    }
                    if is_excluded_governor(clean_tok.as_str()) {
                        if in_affirmative_dest && dest_tail_end_idx.is_none() {
                            dest_tail_end_idx = Some(idx);
                        }
                        in_excl = true;
                        introduced_excl = true;
                        in_affirmative_dest = false;
                        consumed_excl_addr = false;
                    } else if is_affirmative_preposition(clean_tok.as_str()) {
                        let after_mailbox_noun =
                            matches!(clean_tok.as_str(), "to" | "recipient" | "recipients")
                                && matches!(
                                    prev_clean.as_str(),
                                    "inbox" | "mailbox" | "account" | "draft" | "drafts"
                                );
                        let after_leading_send = !introduced_excl
                            && clause_starts_send_verb
                            && matches!(clean_tok.as_str(), "to" | "recipient" | "recipients");
                        if !in_excl
                            || consumed_excl_addr
                            || after_mailbox_noun
                            || after_leading_send
                        {
                            in_excl = false;
                            consumed_excl_addr = false;
                            in_affirmative_dest = true;
                            if dest_tail_start_idx.is_none() {
                                dest_tail_start_idx = Some(idx + 1);
                            }
                        }
                    }

                    if let Some(d) = resolve_word_digest(word) {
                        if in_excl || matches!(prev_clean.as_str(), "as" | "by" | "not" | "from") {
                            consumed_excl_addr = true;
                            classified_non_dest_digests.insert(d);
                        } else if in_affirmative_dest {
                            slot_digests += 1;
                            if !parsed_digests.contains(&d) {
                                parsed_digests.push(d);
                            }
                        } else if !unclassified_digests.contains(&d) {
                            unclassified_digests.push(d);
                        }
                    }
                    if consumed_excl_addr
                        && (word.ends_with(',')
                            || word.ends_with('.')
                            || word.ends_with(')')
                            || word.ends_with(']'))
                    {
                        in_excl = false;
                        consumed_excl_addr = false;
                    }
                    if !clean_tok.is_empty()
                        && !matches!(clean_tok.as_str(), "the" | "my" | "our" | "address")
                    {
                        prev_clean = clean_tok;
                    }
                }

                if let Some(tail_idx) = dest_tail_start_idx {
                    let end_idx = dest_tail_end_idx.unwrap_or(words.len());
                    if tail_idx < end_idx {
                        let tail_str = words[tail_idx..end_idx].join(" ");
                        let tail_has_alpha = tail_str.chars().any(char::is_alphabetic);
                        if tail_has_alpha {
                            let tail_subslots = split_recipient_subslots(&tail_str);
                            let person_subslots: Vec<&String> = tail_subslots
                                .iter()
                                .filter(|s| has_recipient_person_char(s))
                                .collect();
                            if person_subslots.len() > 1 {
                                multi_recipient = true;
                                for sub in &person_subslots {
                                    let sub_has_digest = sub
                                        .split_whitespace()
                                        .any(|w| resolve_word_digest(w).is_some());
                                    if !sub_has_digest {
                                        has_unresolved_destination = true;
                                    }
                                }
                            } else if slot_digests == 1
                                && let Some(only_sub) = person_subslots.first()
                            {
                                let sub_nc = strip_parenthesized_comments(only_sub);
                                let sw: Vec<&str> = sub_nc.split_whitespace().collect();
                                if let Some(a_pos) =
                                    sw.iter().position(|w| resolve_word_digest(w).is_some())
                                {
                                    let addr_tok = sw[a_pos];
                                    let saw_angle_addr =
                                        addr_tok.contains('<') || addr_tok.contains('>');
                                    let preceding_unbracketed_person = !saw_angle_addr
                                        && sw[..a_pos]
                                            .iter()
                                            .any(|w| w.chars().any(char::is_alphabetic));
                                    let trailing_person = sw[a_pos + 1..].iter().any(|w| {
                                        let tw = w.trim_matches(|c: char| {
                                            !c.is_alphanumeric() && c != '<' && c != '>'
                                        });
                                        if tw.contains('<') || tw.contains('>') {
                                            return true;
                                        }
                                        if !tw.chars().any(char::is_alphabetic) {
                                            return false;
                                        }
                                        if strict_ui_control_slot {
                                            return true;
                                        }
                                        let low_tw = tw.to_ascii_lowercase();
                                        !matches!(
                                            low_tw.as_str(),
                                            "once"
                                                | "now"
                                                | "today"
                                                | "immediately"
                                                | "directly"
                                                | "please"
                                                | "about"
                                                | "regarding"
                                                | "saying"
                                                | "with"
                                                | "if"
                                                | "when"
                                                | "before"
                                                | "after"
                                                | "because"
                                        )
                                    });
                                    if preceding_unbracketed_person || trailing_person {
                                        multi_recipient = true;
                                        has_unresolved_destination = true;
                                    }
                                }
                            }
                            if slot_digests > 0 {
                                populated_dest_slots += 1;
                                if populated_dest_slots > 1 {
                                    multi_recipient = true;
                                }
                            } else if !clause_starts_direct_comm
                                && matches!(
                                    words[tail_idx.saturating_sub(1)]
                                        .trim_matches(|c: char| !c.is_alphanumeric())
                                        .to_ascii_lowercase()
                                        .as_str(),
                                    "to" | "recipient" | "recipients"
                                )
                                && (clause_starts_send_verb
                                    || words[..tail_idx].iter().any(|w| {
                                        matches!(
                                            w.trim_matches(|c: char| !c.is_alphanumeric())
                                                .to_ascii_lowercase()
                                                .as_str(),
                                            "send"
                                                | "email"
                                                | "message"
                                                | "dm"
                                                | "inmail"
                                                | "outreach"
                                                | "reply"
                                        )
                                    }))
                            {
                                populated_dest_slots += 1;
                                has_unresolved_destination = true;
                                if populated_dest_slots > 1 {
                                    multi_recipient = true;
                                }
                            }
                        }
                    }
                }
                let is_ui_shortcut_hint = matches!(
                    first_clean.as_str(),
                    "press"
                        | "click"
                        | "tap"
                        | "hit"
                        | "shortcut"
                        | "keyboard"
                        | "enter"
                        | "return"
                        | "cmd"
                        | "command"
                ) || norm.trim_start().starts_with('⌘');
                if ((strict_ui_control_slot && prev_segment_was_affirmative_dest)
                    || prev_segment_was_dest_header)
                    && dest_tail_start_idx.is_none()
                    && !introduced_excl
                    && !in_excl
                    && !is_ui_shortcut_hint
                    && has_recipient_person_char(&norm)
                {
                    multi_recipient = true;
                    has_unresolved_destination = true;
                }
                prev_segment_was_affirmative_dest = dest_tail_start_idx.is_some();
                prev_segment_was_dest_header = false;
                carry_unconsumed_exclusion = in_excl && !consumed_excl_addr;
            }
        }
    }

    // Global raw-address accounting invariant (`P0-D`): EVERY raw `local@domain` digest anywhere
    // in `without_hash` (including inside brackets, tabs, or inline annotations) that was neither
    // affirmatively resolved as a destination nor classified as a single sender / prose reference
    // MUST be preserved in `unclassified_digests` and mark destination evidence unresolved!
    for raw_d in extract_all_raw_recipient_entity_digests(without_hash) {
        if !parsed_digests.contains(&raw_d)
            && !classified_non_dest_digests.contains(&raw_d)
            && !unclassified_digests.contains(&raw_d)
        {
            unclassified_digests.push(raw_d);
        }
    }

    let has_unexplained_extra_digest = unclassified_digests
        .iter()
        .any(|d| !parsed_digests.contains(d) && !classified_non_dest_digests.contains(d));
    if has_unexplained_extra_digest
        && (!parsed_digests.is_empty()
            || populated_dest_slots > 0
            || unclassified_digests.len() > 1
            || !explicit_ent_digests.is_empty())
    {
        multi_recipient = true;
        has_unresolved_destination = true;
    }

    if parsed_digests.len() > 1 {
        multi_recipient = true;
    }
    if has_unresolved_destination && (!parsed_digests.is_empty() || populated_dest_slots > 1) {
        multi_recipient = true;
    }

    let mut destination_digests = if has_unresolved_destination {
        Vec::new()
    } else {
        parsed_digests
    };
    if !has_unresolved_destination && !multi_recipient {
        for d in explicit_ent_digests {
            if !destination_digests.contains(&d) {
                destination_digests.push(d);
            }
        }
        if destination_digests.len() > 1 {
            multi_recipient = true;
        }
    }

    RecipientDestinationAnalysis {
        destination_digests,
        multi_recipient,
        has_unresolved_destination,
    }
}

/// Extracts ONLY affirmative recipient destination digests (`#ent=<16hex>` and `local@domain`
/// addresses governed by affirmative destination headers/prepositions without unresolved or
/// conflicting destination slots) (`P0-D`).
pub fn extract_recipient_destination_entity_digests(raw: &str) -> Vec<String> {
    analyze_recipient_destination_evidence(raw).destination_digests
}

/// Convenience wrapper returning a digest ONLY when `raw` identifies a single unambiguous recipient.
pub fn extract_recipient_entity_digest(raw: &str) -> Option<String> {
    let analysis = analyze_recipient_destination_evidence(raw);
    if analysis.multi_recipient
        || analysis.has_unresolved_destination
        || analysis.destination_digests.len() != 1
    {
        None
    } else {
        analysis.destination_digests.into_iter().next()
    }
}

/// Evaluates multi-recipient indicators on untrusted/displayed AX text WITHOUT honoring `#ent=` tags (`P0-D`).
pub fn label_indicates_multiple_recipients_raw(raw_ax: &str) -> bool {
    label_indicates_multiple_recipients_inner(raw_ax, false)
}

/// Detects multi-recipient UI controls (`P0-D`) across unfolded headers, CC/BCC fields, and
/// display-name recipient lists (e.g. `"To: alice@example.com\nTo:\n Bob Smith"`,
/// `"Send Email to alice@example.com and Bob Smith"`, `"Send DM to Alice, Bob"`, `"CC: team"`).
pub fn label_indicates_multiple_recipients(raw: &str) -> bool {
    label_indicates_multiple_recipients_inner(raw, true)
}

fn label_indicates_multiple_recipients_inner(raw: &str, honor_internal_tags: bool) -> bool {
    if honor_internal_tags && raw.contains("#multi_recip=1") {
        return true;
    }
    let analysis = analyze_recipient_destination_evidence_inner(
        raw,
        honor_internal_tags,
        None,
        !honor_internal_tags,
    );
    if analysis.multi_recipient || analysis.destination_digests.len() > 1 {
        return true;
    }
    let all_digests = if honor_internal_tags {
        extract_all_recipient_entity_digests(raw)
    } else {
        extract_all_raw_recipient_entity_digests(raw)
    };
    if all_digests.len() > 1
        && (analysis.destination_digests.len() > 1 || analysis.has_unresolved_destination)
    {
        return true;
    }
    let cleaned_cow;
    let without_meta = if honor_internal_tags {
        cleaned_cow = strip_internal_ax_metadata_tags(raw);
        cleaned_cow.trim()
    } else {
        raw.trim()
    };
    let without_meta_unwrapped = unwrap_non_benign_brackets(&normalize_horizontal_ws(without_meta));
    let without_meta_norm = normalize_horizontal_ws(&without_meta_unwrapped);
    let low = without_meta_norm.to_ascii_lowercase();
    if without_meta_norm.contains('@') {
        if value_contains_multiple_recipient_slots(&without_meta_norm) {
            return true;
        }
        for sep in [" and ", " & ", ",", ";", "，", "、", "；", " + "] {
            if let Some((left, right)) = low.split_once(sep) {
                let left_has_recipient = left.contains('@')
                    || left
                        .rsplit_once(':')
                        .map(|(_, after_colon)| after_colon.trim())
                        .is_some_and(|s| s.chars().any(char::is_alphabetic));
                let right_has_name = right.trim().chars().any(char::is_alphabetic);
                if left_has_recipient && right_has_name {
                    return true;
                }
            }
        }
    } else if value_contains_multiple_recipient_slots(&without_meta_norm) {
        return true;
    }
    false
}

/// Extracts every `local@domain` email digest from untrusted/displayed AX text WITHOUT honoring
/// embedded `#ent=` tags (`P0-D`).
pub fn extract_all_raw_recipient_entity_digests(raw_ax: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in raw_ax.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | '{' | '}' | ';' | ',' | '"' | '\''
            )
    }) {
        let cleaned = normalize_entity_claim_key(word);
        if let Some((local, domain)) = cleaned.split_once('@')
            && !local.is_empty()
            && !domain.is_empty()
            && domain.contains('.')
        {
            let d = hash_entity_claim_key(&cleaned);
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    out
}

/// Evaluates recipient destination evidence across an entire `AxElement` (`P0-D`, `SPEC.md:32`):
/// - Trusts `#ent=`, `#multi_recip=1`, and `#ambig_recip=1` ONLY on internal `el.native_hash`;
/// - Evaluates displayed `el.label` strictly via raw AX rules (`honor_internal_tags = false`) so
///   untrusted UI text containing `#ent=<digest>` can NEVER fabricate recipient authorization;
/// - Enforces an explicit control-wide ambiguity veto: any unresolved destination (`#ambig_recip=1`
///   or `"To: Bob Smith"`) or multi-recipient marker in EITHER `native_hash` or `label` clears
///   `destination_digests` across the entire control!
pub fn analyze_ax_element_recipient_evidence(el: &AxElement) -> RecipientDestinationAnalysis {
    let native_a = analyze_recipient_destination_evidence_inner(&el.native_hash, true, None, true);
    let verified_redacted = if !native_a.multi_recipient
        && !native_a.has_unresolved_destination
        && native_a.destination_digests.len() == 1
        && el.label.matches("[redacted-sensitive-label]").count() == 1
    {
        Some(native_a.destination_digests[0].as_str())
    } else {
        None
    };
    let label_a =
        analyze_recipient_destination_evidence_inner(&el.label, false, verified_redacted, true);
    let has_unresolved = native_a.has_unresolved_destination || label_a.has_unresolved_destination;
    let mut merged: Vec<String> = Vec::new();
    for d in native_a
        .destination_digests
        .iter()
        .chain(label_a.destination_digests.iter())
    {
        if !merged.contains(d) {
            merged.push(d.clone());
        }
    }
    let multi = native_a.multi_recipient
        || label_a.multi_recipient
        || merged.len() > 1
        || label_indicates_multiple_recipients_inner(&el.native_hash, true)
        || label_indicates_multiple_recipients_inner(&el.label, false)
        || (has_unresolved && !merged.is_empty());
    let destination_digests = if has_unresolved || multi {
        Vec::new()
    } else {
        merged
    };
    RecipientDestinationAnalysis {
        destination_digests,
        multi_recipient: multi,
        has_unresolved_destination: has_unresolved,
    }
}

fn has_non_composer_input_token(low: &str) -> bool {
    let tokens: Vec<&str> = low
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let has_tok = |w: &str| tokens.contains(&w);
    let has_pair = |a: &str, b: &str| tokens.windows(2).any(|win| win[0] == a && win[1] == b);
    // Word-boundary match ONLY (`"search"` != `"research"`, `"find"` != `"finding"`, `"url"` != `"curl"`):
    has_tok("search")
        || has_tok("filter")
        || has_tok("find")
        || has_tok("url")
        || has_pair("address", "bar")
}

fn has_positive_composer_semantics(low: &str) -> bool {
    let trimmed = low.trim();
    trimmed == "message"
        || trimmed.starts_with("message ")
        || trimmed.starts_with("message:")
        || trimmed.starts_with("reply")
        || trimmed.starts_with("compose")
        || trimmed.starts_with("chat ")
        || trimmed == "chat"
        || trimmed.starts_with("dm ")
        || trimmed.starts_with("direct message")
        || trimmed.starts_with("comment")
        || trimmed.starts_with("write to ")
        || trimmed.contains("write a message")
        || trimmed.contains("type a message")
        || trimmed.contains("send a message")
}

fn label_is_dedicated_search_or_url_box(role_low: &str, low: &str) -> bool {
    if role_low.contains("search") {
        return true;
    }
    if has_positive_composer_semantics(low) {
        return false;
    }
    has_non_composer_input_token(low)
}

/// Identifies message/chat/reply composer inputs where pressing plain `Return`/`Enter` can submit
/// an outbound message (`P0-E` + `P0-C`), checking positive composer semantics BEFORE search-box
/// exclusions so `"Message #research"` AND `"Message #search-team"` are always recognized!
pub fn element_is_enter_to_send_composer(el: &AxElement) -> bool {
    let role_low = el.role.trim().to_ascii_lowercase();
    let low = el.label.to_ascii_lowercase();
    if label_is_dedicated_search_or_url_box(&role_low, &low) {
        return false;
    }
    if element_has_messaging_submission_risk(el) {
        return true;
    }
    has_positive_composer_semantics(&low)
        || low.contains("message ")
        || low.contains("reply")
        || low.contains("direct message")
        || low.contains("chat")
        || low.contains("comment")
}

/// Identifies unlabeled or role-echoed native text inputs (`"TextArea"`, `"TextField"`, `"Edit"`, etc.)
/// where pressing `Return`/`Enter` inside a messaging application or active outreach mission can submit
/// an outbound message without explicit `"Message"` wording (`P0-C`).
pub fn element_is_generic_or_unlabeled_text_input(el: &AxElement) -> bool {
    let role_low = el.role.trim().to_ascii_lowercase();
    if !matches!(
        role_low.as_str(),
        "textarea" | "textfield" | "text" | "edit" | "input" | "textbox" | "combobox"
    ) {
        return false;
    }
    let low = el.label.trim().to_ascii_lowercase();
    if label_is_dedicated_search_or_url_box(&role_low, &low)
        || low
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|t| t == "subject")
    {
        return false;
    }
    low.is_empty()
        || matches!(
            low.as_str(),
            "textarea"
                | "textfield"
                | "text"
                | "text area"
                | "text field"
                | "text input"
                | "edit"
                | "input"
                | "editor"
                | "textbox"
                | "combobox"
                | "webarea"
                | "group"
        )
}

/// Identifies any editable non-search text input (`textfield`, `textarea`, `combobox`, `edit`, etc.)
/// where pressing `Return`/`Enter` inside a messaging application can submit draft text (`P0-C`),
/// preserving positive composers such as `"Message #search-team"` and `"Message #research"`.
pub fn element_is_editable_text_input(el: &AxElement) -> bool {
    let role_low = el.role.trim().to_ascii_lowercase();
    if !matches!(
        role_low.as_str(),
        "textarea" | "textfield" | "text" | "edit" | "input" | "textbox" | "combobox"
    ) {
        return false;
    }
    let low = el.label.trim().to_ascii_lowercase();
    !label_is_dedicated_search_or_url_box(&role_low, &low)
        && !low
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|t| t == "subject")
}

fn ax_hash_metadata_suffix(native_hash: &str) -> &str {
    native_hash
        .find('#')
        .map(|idx| &native_hash[idx..])
        .unwrap_or("")
}

/// Matches a live focused `AxElement` against `ax_snapshot`, supporting BOTH exact synthetic IDs
/// and native `AXFocusedUIElement` queries (`id == "focused"`, `native_hash == "ax-focused-..."`)
/// by requiring identical `(role, label, is_password, #ent/#risk metadata)` plus matching screen
/// geometry (`<= 6 px`) or a unique snapshot match (`P1 · Native keyboard authorization`).
pub fn focused_ax_element_matches_snapshot(focused: &AxElement, ax_snapshot: &[AxElement]) -> bool {
    if focused.id != "focused" {
        return ax_snapshot.iter().any(|ae| {
            ae.id == focused.id
                && ae.role == focused.role
                && ae.label == focused.label
                && ae.is_password == focused.is_password
                && ae.native_hash == focused.native_hash
        });
    }
    let foc_meta = ax_hash_metadata_suffix(&focused.native_hash);
    let matching: Vec<&AxElement> = ax_snapshot
        .iter()
        .filter(|ae| {
            ae.role == focused.role
                && ae.label == focused.label
                && ae.is_password == focused.is_password
                && ax_hash_metadata_suffix(&ae.native_hash) == foc_meta
        })
        .collect();
    if matching.is_empty() {
        return false;
    }
    let has_foc_geom = focused.rect_px.width > 0 && focused.rect_px.height > 0;
    if has_foc_geom {
        matching.iter().any(|ae| {
            ae.rect_px.width > 0
                && ae.rect_px.height > 0
                && (ae.rect_px.x - focused.rect_px.x).abs() <= 6
                && (ae.rect_px.y - focused.rect_px.y).abs() <= 6
                && (ae.rect_px.width as i32 - focused.rect_px.width as i32).abs() <= 6
                && (ae.rect_px.height as i32 - focused.rect_px.height as i32).abs() <= 6
        })
    } else {
        matching.len() == 1
    }
}

/// Classifies raw pre-redaction AX attributes into a compact local risk tag so `SafetyGate` and
/// mission submission accounting retain irreversible-action semantics even when `scrub_ax_label`
/// redacts sensitive tokens, OTPs, account numbers, or emails inside the label (`P0-06` + `P0-D`).
pub fn classify_raw_label_risk_tag(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || safe_cancel_button_regex().is_match(trimmed) {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    if always_confirm_destructive_regex().is_match(trimmed) {
        if low.contains("pay")
            || low.contains("purchase")
            || low.contains("buy")
            || low.contains("checkout")
            || low.contains("place order")
            || low.contains("wire")
            || low.contains("transfer")
            || low.contains("delete forever")
            || low.contains("empty trash")
            || low.contains("rm -rf")
            || low.contains("drop table")
            || low.contains("format")
            || low.contains("password")
            || low.contains("credential")
            || low.contains("api key")
        {
            return Some("financial_or_cred");
        }
        return Some("destructive");
    }
    if messaging_submission_regex().is_match(trimmed) {
        // `P0-D`: Strip `@`-containing email address tokens BEFORE matching channel words so
        // `"Send Message to email@example.com"` or `"Send DM to outreach@acme.io"` NEVER derives
        // `send_email` / `send_outreach` from the recipient address itself!
        let non_addr_words: Vec<String> = trimmed
            .split_whitespace()
            .filter(|w| !w.contains('@'))
            .flat_map(|w| w.split(|c: char| !c.is_ascii_alphanumeric()))
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase)
            .collect();
        let has_word = |target: &str| non_addr_words.iter().any(|w| w == target);
        let has_pair = |a: &str, b: &str| {
            non_addr_words
                .windows(2)
                .any(|win| win[0] == a && win[1] == b)
        };

        if has_word("publish") || has_word("publishes") || has_word("publishing") {
            return Some("publish");
        }
        let has_send = has_word("send") || has_word("sends") || has_word("sending");
        let has_submit = has_word("submit") || has_word("submits") || has_word("submitting");
        if has_submit && !has_send {
            return Some("submit_form");
        }
        if has_word("inmail") || has_word("inmails") {
            return Some("send_inmail");
        }
        if has_word("dm")
            || has_word("dms")
            || has_pair("direct", "message")
            || has_pair("direct", "messages")
        {
            return Some("send_dm");
        }
        if has_word("email") || has_word("emails") || has_word("mail") || has_pair("e", "mail") {
            return Some("send_email");
        }
        if has_word("outreach") {
            return Some("send_outreach");
        }
        return Some("send_message");
    }
    None
}

pub fn extract_ax_risk_tag(native_hash: &str) -> Option<&str> {
    let (_, rest) = native_hash.split_once("#risk=")?;
    let len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if len == 0 { None } else { Some(&rest[..len]) }
}

/// Returns the specific submission channel family (`"publish"`, `"submit"`, `"inmail"`, `"dm"`,
/// `"email"`, `"outreach"`, `"message"`) of a UI control (`P0-D`).
pub fn classify_element_submission_family(el: &AxElement) -> Option<&'static str> {
    if let Some(tag) = extract_ax_risk_tag(&el.native_hash) {
        match tag {
            "publish" => return Some("publish"),
            "submit_form" => return Some("submit"),
            "send_inmail" => return Some("inmail"),
            "send_dm" => return Some("dm"),
            "send_email" => return Some("email"),
            "send_outreach" => return Some("outreach"),
            "send_message" => return Some("message"),
            _ => {}
        }
    }
    match classify_raw_label_risk_tag(&el.label) {
        Some("publish") => Some("publish"),
        Some("submit_form") => Some("submit"),
        Some("send_inmail") => Some("inmail"),
        Some("send_dm") => Some("dm"),
        Some("send_email") => Some("email"),
        Some("send_outreach") => Some("outreach"),
        Some("send_message") => Some("message"),
        _ => None,
    }
}

pub fn element_has_messaging_submission_risk(el: &AxElement) -> bool {
    classify_element_submission_family(el).is_some()
}

fn extract_leading_safe_action_prefix(trimmed: &str) -> Option<String> {
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    let first = words
        .first()?
        .trim_matches(|c: char| !c.is_ascii_alphabetic())
        .to_ascii_lowercase();
    let second = words
        .get(1)
        .map(|w| {
            w.trim_matches(|c: char| !c.is_ascii_alphabetic())
                .to_ascii_lowercase()
        })
        .unwrap_or_default();
    let starts_with_safe_action = match first.as_str() {
        "send" | "sends" | "sending" | "submit" | "submits" | "submitting" | "publish"
        | "publishes" | "publishing" | "delete" | "deletes" | "deleting" | "remove" | "removes"
        | "removing" | "erase" | "erases" | "erasing" | "format" | "buy" | "buys" | "buying"
        | "purchase" | "purchases" | "purchasing" | "pay" | "pays" | "paying" | "checkout"
        | "wire" | "transfer" => true,
        "empty" => second == "trash",
        "place" => second == "order",
        "cancel" => second == "subscription",
        _ => false,
    };
    if !starts_with_safe_action {
        return None;
    }
    let mut kept = Vec::new();
    for w in words.into_iter().take(4) {
        if strict_secret_only_regex().is_match(w)
            || private_label_regex().is_match(w)
            || w.chars().any(|c| c.is_ascii_digit())
        {
            break;
        }
        kept.push(w);
    }
    if kept.is_empty() {
        None
    } else {
        Some(kept.join(" "))
    }
}

/// Scrubs control labels of emails, URLs, 6+ digit OTPs, and API tokens before
/// any control hint leaves the local machine (adopted from OpenSky `controls/linux.js`),
/// while preserving non-sensitive action prefixes (e.g. `Send Outreach to [redacted-sensitive-label]`)
/// so local Two-Tier Safety Gate classification never loses `Send` / `Delete` / `Pay` verbs.
pub fn scrub_ax_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if strict_secret_only_regex().is_match(trimmed) {
        if let Some(prefix) = extract_leading_safe_action_prefix(trimmed) {
            return format!("{prefix} [redacted-sensitive-label]")
                .chars()
                .take(96)
                .collect();
        }
        return "[redacted-sensitive-label]".to_string();
    }
    if private_label_regex().is_match(trimmed) {
        let words: Vec<&str> = trimmed.split_whitespace().collect();
        if words.len() <= 1 {
            return "[redacted-sensitive-label]".to_string();
        }
        let redacted_words: Vec<&str> = words
            .into_iter()
            .map(|w| {
                if private_label_regex().is_match(w) {
                    "[redacted-sensitive-label]"
                } else {
                    w
                }
            })
            .collect();
        let joined = redacted_words.join(" ");
        return joined.chars().take(96).collect();
    }
    trimmed.chars().take(96).collect()
}

/// Local-only (`127.0.0.1` loopback System-1 Metal decider) label sanitizer:
/// redacts OTPs, API keys, passwords, and bearer tokens while keeping non-secret UI labels
/// distinguishable so local `JevK5-4B` never collapses distinct buttons into identical placeholders.
pub fn scrub_ax_label_local_only(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if strict_secret_only_regex().is_match(trimmed) {
        if let Some(prefix) = extract_leading_safe_action_prefix(trimmed) {
            return format!("{prefix} [redacted-secret]")
                .chars()
                .take(96)
                .collect();
        }
        "[redacted-secret]".to_string()
    } else {
        trimmed.chars().take(96).collect()
    }
}

fn split_chord_tokens(raw: &str) -> Vec<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed == "-" {
        return vec!["-".to_string()];
    }
    if let Some(prefix) = trimmed
        .strip_suffix("+-")
        .or_else(|| trimmed.strip_suffix("--"))
    {
        let mut out: Vec<String> = prefix
            .split(['+', '-'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
        out.push("-".to_string());
        return out;
    }
    trimmed
        .split(['+', '-'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub fn canonicalize_key_token(raw_key: &str) -> String {
    match raw_key.trim().to_ascii_lowercase().as_str() {
        "return" | "enter" => "enter".into(),
        "backspace" | "bksp" | "delete" | "del" => "backspace".into(),
        "esc" | "escape" => "escape".into(),
        "left" | "arrowleft" => "left".into(),
        "right" | "arrowright" => "right".into(),
        "down" | "arrowdown" => "down".into(),
        "up" | "arrowup" => "up".into(),
        "=" | "equal" => "=".into(),
        "-" | "minus" => "-".into(),
        "[" | "bracketleft" => "[".into(),
        "]" | "bracketright" => "]".into(),
        "'" | "quote" => "'".into(),
        ";" | "semicolon" => ";".into(),
        "\\" | "backslash" => "\\".into(),
        "," | "comma" => ",".into(),
        "/" | "slash" => "/".into(),
        "." | "period" => ".".into(),
        "`" | "grave" => "`".into(),
        other => other.to_string(),
    }
}

pub fn normalize_hotkey_chord(raw: &str) -> String {
    if let Ok(parsed) = slipstream_compat::parse_canonical_chord(raw, true) {
        let mut parts = Vec::new();
        if parsed.cmd || parsed.ctrl {
            parts.push("primary".to_string());
        }
        if parsed.alt {
            parts.push("alt".to_string());
        }
        if parsed.shift {
            parts.push("shift".to_string());
        }
        if !parsed.key.is_empty() {
            let k = match parsed.key.as_str() {
                "cmd" | "ctrl" => "primary",
                other => other,
            };
            if !parts.iter().any(|p| p == k) {
                parts.push(k.to_string());
            }
        }
        return parts.join("+");
    }
    let mut has_primary = false;
    let mut has_shift = false;
    let mut has_alt = false;
    let mut key = String::new();

    for part in split_chord_tokens(raw) {
        match part.as_str() {
            "cmd" | "command" | "meta" | "super" | "ctrl" | "control" | "primary" => {
                has_primary = true;
            }
            "shift" => has_shift = true,
            "alt" | "opt" | "option" => has_alt = true,
            other => key = canonicalize_key_token(other),
        }
    }

    let mut parts = Vec::new();
    if has_primary {
        parts.push("primary".to_string());
    }
    if has_alt {
        parts.push("alt".to_string());
    }
    if has_shift {
        parts.push("shift".to_string());
    }
    if !key.is_empty() {
        parts.push(key);
    }
    parts.join("+")
}

/// Platform-accurate hotkey/key signature canonicalizer for `NoOpLoopBreaker` (`P1-01`):
/// keeps Command (`cmd`/`command`/`primary`) distinct from Control (`ctrl`/`control`), while
/// collapsing aliases that emit the exact same OS keycode (`esc`/`escape`, `left`/`arrowleft`,
/// `return`/`enter`, `backspace`/`delete`, `minus`/`-`, etc.).
pub fn canonicalize_chord_for_signature(raw: &str) -> String {
    if let Ok(parsed) = slipstream_compat::parse_canonical_chord(raw, true) {
        let mut parts = Vec::new();
        if parsed.cmd {
            parts.push("cmd".to_string());
        }
        if parsed.ctrl {
            parts.push("ctrl".to_string());
        }
        if parsed.alt {
            parts.push("alt".to_string());
        }
        if parsed.shift {
            parts.push("shift".to_string());
        }
        if !parsed.key.is_empty() && !parts.contains(&parsed.key) {
            parts.push(parsed.key);
        }
        return parts.join("+");
    }
    let mut has_cmd = false;
    let mut has_ctrl = false;
    let mut has_alt = false;
    let mut has_shift = false;
    let mut key = String::new();

    for part in split_chord_tokens(raw) {
        match part.as_str() {
            "cmd" | "command" | "meta" | "super" | "primary" => has_cmd = true,
            "ctrl" | "control" => has_ctrl = true,
            "alt" | "opt" | "option" => has_alt = true,
            "shift" => has_shift = true,
            other => key = canonicalize_key_token(other),
        }
    }

    let mut parts = Vec::new();
    if has_cmd {
        parts.push("cmd".to_string());
    }
    if has_ctrl {
        parts.push("ctrl".to_string());
    }
    if has_alt {
        parts.push("alt".to_string());
    }
    if has_shift {
        parts.push("shift".to_string());
    }
    if !key.is_empty() {
        parts.push(key);
    }
    parts.join("+")
}

pub fn canonicalize_app_name_for_signature(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches(['"', '\'']).trim();
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches(".app")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "settings" | "system settings" | "system preferences" | "preferences" => {
            "system settings".into()
        }
        "chrome" | "google chrome" => "google chrome".into(),
        "notes" | "apple notes" => "notes".into(),
        "mail" | "apple mail" => "mail".into(),
        "messages" | "imessage" => "messages".into(),
        "calculator" | "calc" => "calculator".into(),
        "excel" | "microsoft excel" => "microsoft excel".into(),
        "textedit" | "text edit" => "textedit".into(),
        other => other.to_string(),
    }
}

/// Resolves all AX controls whose verified pixel bounds (`rect_px`) contain the normalized point
/// `norm_pt` (`0..=1000` within `space_rect_px`), ordered from smallest-area innermost control to
/// outer container (`P0-12`).
pub fn matching_ax_elements_at_norm_point<'a>(
    norm_pt: (i32, i32),
    space_rect_px: crate::platform::RectPx,
    ax_elements: &'a [AxElement],
) -> Vec<&'a AxElement> {
    let px =
        space_rect_px.x + ((norm_pt.0 as i64 * space_rect_px.width.max(1) as i64) / 1000) as i32;
    let py =
        space_rect_px.y + ((norm_pt.1 as i64 * space_rect_px.height.max(1) as i64) / 1000) as i32;
    let mut hits: Vec<&'a AxElement> = ax_elements
        .iter()
        .filter(|e| {
            if e.rect_px.width > 0 && e.rect_px.height > 0 {
                e.rect_px.intersects_padded(px, py, 2)
            } else {
                (e.norm_center.0 - norm_pt.0).abs() <= 5 && (e.norm_center.1 - norm_pt.1).abs() <= 5
            }
        })
        .collect();
    hits.sort_by_key(|e| {
        let area = (e.rect_px.width as u64).saturating_mul(e.rect_px.height as u64);
        let dist = ((e.norm_center.0 - norm_pt.0) as i64).pow(2)
            + ((e.norm_center.1 - norm_pt.1) as i64).pow(2);
        (area, dist)
    });
    hits
}

pub fn has_ambiguous_actionable_overlap(single_point_hits: &[&AxElement]) -> bool {
    let actionable: Vec<&&AxElement> = single_point_hits
        .iter()
        .filter(|e| is_actionable_ax_role(&e.role))
        .collect();
    actionable.len() >= 2
        && actionable.windows(2).any(|pair| {
            pair[0].id != pair[1].id && !pair[0].label.eq_ignore_ascii_case(&pair[1].label)
        })
}

pub fn is_actionable_ax_role(role: &str) -> bool {
    matches!(
        role.trim().to_ascii_lowercase().as_str(),
        "button"
            | "axbutton"
            | "link"
            | "axlink"
            | "menuitem"
            | "axmenuitem"
            | "checkbox"
            | "axcheckbox"
            | "radiobutton"
            | "axradiobutton"
            | "textfield"
            | "axtextfield"
            | "textarea"
            | "axtextarea"
            | "searchfield"
            | "axsearchfield"
            | "password"
            | "securetextfield"
            | "axsecuretextfield"
            | "combobox"
            | "axcombobox"
            | "menubutton"
            | "axmenubutton"
            | "popupbutton"
            | "axpopupbutton"
            | "tab"
            | "axtab"
            // Interactive even when the native snapshot admits them only
            // as disabled geometry. Match both raw and normalized AX roles.
            | "slider"
            | "axslider"
            | "incrementor"
            | "axincrementor"
            | "switch"
            | "axswitch"
            | "disclosuretriangle"
            | "axdisclosuretriangle"
            | "colorwell"
            | "axcolorwell"
            | "scrollbar"
            | "axscrollbar"
            | "splitter"
            | "axsplitter"
            | "handle"
            | "axhandle"
            | "growarea"
            | "axgrowarea"
            | "rulermarker"
            | "axrulermarker"
            | "menubaritem"
            | "axmenubaritem"
            | "timefield"
            | "axtimefield"
            | "datefield"
            | "axdatefield"
    )
}

/// Fingerprints a mutating step so identical retries against an unchanged frame
/// halt immediately instead of spam-clicking (`saadkamal/opensky` `controls/guard.js`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActionSignature(pub String);

impl ActionSignature {
    pub fn from_command(cmd: &DslCommand, resolved_el: Option<&AxElement>) -> Option<Self> {
        if !cmd.is_mutating() {
            return None;
        }
        let sig = match cmd {
            DslCommand::Click { target } | DslCommand::DoubleClick { target } => {
                if let Some(el) = resolved_el {
                    format!("click:{}:{}", el.window_id, el.native_hash)
                } else if let Some(TargetSpec::NormPoint { x, y }) = target {
                    format!("click-grid:{}:{}", x / 5, y / 5)
                } else {
                    format!("click:{target:?}")
                }
            }
            DslCommand::Scroll { dy, dx } => format!("scroll:{dy}:{dx}"),
            DslCommand::Hotkey { chord } => {
                format!("hotkey:{}", canonicalize_chord_for_signature(chord))
            }
            DslCommand::Press { key } => {
                format!("press:{}", canonicalize_chord_for_signature(key))
            }
            DslCommand::OpenApp { name } => {
                format!("open_app:{}", canonicalize_app_name_for_signature(name))
            }
            DslCommand::Text { value } | DslCommand::Type { value } => format!("text:{value}"),
            other => format!("{other:?}"),
        };
        Some(Self(sig))
    }
}

#[derive(Debug, Default)]
pub struct NoOpLoopBreaker {
    last_signature: Option<ActionSignature>,
    last_frame_hash: Option<[u8; 32]>,
    last_square: Option<VerifiedSquare>,
}

impl NoOpLoopBreaker {
    pub fn check(
        &self,
        sig: Option<&ActionSignature>,
        current_frame_hash: [u8; 32],
    ) -> Result<(), &'static str> {
        self.check_observed(sig, current_frame_hash, None)
    }

    pub(crate) fn check_observed(
        &self,
        sig: Option<&ActionSignature>,
        current_frame_hash: [u8; 32],
        square: Option<VerifiedSquare>,
    ) -> Result<(), &'static str> {
        let Some(sig) = sig else {
            return Ok(());
        };
        // A control can repaint internally without changing any AX metadata.
        // Require positive evidence from BOTH turns. A new command, time,
        // jitter or a different colour test cannot establish visual progress.
        let moved = self
            .last_square
            .zip(square)
            .is_some_and(|(old, new)| new.moved_from(old));
        if self.last_signature.as_ref() == Some(sig)
            && self.last_frame_hash == Some(current_frame_hash)
            && !moved
        {
            return Err("Paused · That action had no visible effect.");
        }
        Ok(())
    }

    pub fn record(&mut self, sig: Option<ActionSignature>, current_frame_hash: [u8; 32]) {
        self.record_observed(sig, current_frame_hash, None);
    }

    pub(crate) fn record_observed(
        &mut self,
        sig: Option<ActionSignature>,
        current_frame_hash: [u8; 32],
        square: Option<VerifiedSquare>,
    ) {
        if let Some(sig) = sig {
            self.last_signature = Some(sig);
            self.last_frame_hash = Some(current_frame_hash);
            self.last_square = square;
        }
    }

    pub fn check_and_record(
        &mut self,
        sig: Option<ActionSignature>,
        current_frame_hash: [u8; 32],
    ) -> Result<(), &'static str> {
        self.check(sig.as_ref(), current_frame_hash)?;
        self.record(sig, current_frame_hash);
        Ok(())
    }

    pub fn reset(&mut self) {
        self.last_signature = None;
        self.last_frame_hash = None;
        self.last_square = None;
    }
}

/// Anti-reward-hacking & existing-window resolver (mitigates Skydive's GeoGuessr
/// browser-cheat and obsolete-Spotlight-binary bugs).
pub fn find_already_open_window<'a>(
    requested_app: &str,
    visible_windows: &'a [WindowSummary],
) -> Option<&'a WindowSummary> {
    let needle = requested_app
        .trim()
        .trim_end_matches(".app")
        .to_ascii_lowercase();
    visible_windows.iter().find(|w| {
        w.app_name.to_ascii_lowercase().contains(&needle)
            || w.title.to_ascii_lowercase().contains(&needle)
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemOneSafetyScore {
    pub irreversible_risk_prob: f64,
    pub target_confidence_prob: f64,
    pub abstained: bool,
}

impl Default for SystemOneSafetyScore {
    fn default() -> Self {
        Self {
            irreversible_risk_prob: 0.0,
            target_confidence_prob: 0.95,
            abstained: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SafetyVerdict {
    Allow,
    RequireConfirmation {
        reason: String,
        require_biometric: bool,
    },
    BlockHard {
        reason: String,
    },
}

/// Two-Tier Synchronous Client-Enforced Safety Gate.
/// - Never false-blocks benign high-confidence clicks (fixing Skydive's speed-chess forfeit).
/// - Hard-blocks password fields & secure input state.
/// - Requires explicit user confirmation (`Enter` / Touch ID / Windows Hello) on
///   irreversible actions (`send`, `delete`, `pay`, `credentials`) or low-confidence
///   high-speed mutations.
#[derive(Debug, Clone)]
pub struct SafetyGate {
    pub risk_confirm_threshold: f64,
    pub min_confidence_without_confirm: f64,
    pub stay_in_bound_app_only: bool,
}

impl Default for SafetyGate {
    fn default() -> Self {
        Self {
            risk_confirm_threshold: 0.35,
            min_confidence_without_confirm: 0.55,
            stay_in_bound_app_only: false,
        }
    }
}

impl SafetyGate {
    pub fn evaluate(
        &self,
        cmd: &DslCommand,
        resolved_el: Option<&AxElement>,
        secure_input_active: bool,
        s1_score: &SystemOneSafetyScore,
    ) -> SafetyVerdict {
        self.evaluate_with_scope(cmd, resolved_el, secure_input_active, s1_score, false)
    }

    pub fn evaluate_with_scope(
        &self,
        cmd: &DslCommand,
        resolved_el: Option<&AxElement>,
        secure_input_active: bool,
        s1_score: &SystemOneSafetyScore,
        preconfirmed_messaging: bool,
    ) -> SafetyVerdict {
        if !cmd.is_mutating() {
            return SafetyVerdict::Allow;
        }

        if let Some(el) = resolved_el
            && el.is_password
        {
            return SafetyVerdict::BlockHard {
                reason: "Refused action on password or credential field.".into(),
            };
        }

        if secure_input_active
            && matches!(
                cmd,
                DslCommand::Text { .. }
                    | DslCommand::Type { .. }
                    | DslCommand::PasteTsv { .. }
                    | DslCommand::Hotkey { .. }
                    | DslCommand::Press { .. }
            )
        {
            return SafetyVerdict::BlockHard {
                reason: "OS Secure Input is active (password prompt focused); typing refused."
                    .into(),
            };
        }

        // Block destructive shell commands inside typed OR TSV-pasted text while allowing normal English prose (`P0`)
        if let DslCommand::Text { value }
        | DslCommand::Type { value }
        | DslCommand::PasteTsv { tsv: value } = cmd
            && shell_destructive_text_regex().is_match(value)
        {
            return SafetyVerdict::RequireConfirmation {
                reason: format!("Destructive shell command detected: '{value}'"),
                require_biometric: true,
            };
        }

        // `P0-C` + `P1`: Non-submitting pointer/scroll commands (`double_click`, `right_click`,
        // `drag`, `move`, `scroll`) must NEVER inherit single-send `preconfirmed_messaging` authorization!
        let effective_preconfirmed_messaging = preconfirmed_messaging
            && !matches!(
                cmd,
                DslCommand::DoubleClick { .. }
                    | DslCommand::RightClick { .. }
                    | DslCommand::Drag { .. }
                    | DslCommand::Move { .. }
                    | DslCommand::Scroll { .. }
            );

        // Normalize hotkey and press chords (`cmd+return`, `command-delete`, `ctrl+enter`,
        // `cmd+shift+backspace`, `cmd+q`, `press cmd+return`, etc.) so neither alias spellings
        // nor `Press` arguments can bypass confirmation checks!
        let mut is_enter_or_space_activation = false;
        if let DslCommand::Hotkey { chord } | DslCommand::Press { key: chord } = cmd {
            let norm_chord = normalize_hotkey_chord(chord);
            if matches!(
                norm_chord.as_str(),
                "primary+backspace" | "primary+shift+backspace" | "primary+q" | "alt+f4"
            ) {
                return SafetyVerdict::RequireConfirmation {
                    reason: format!("Sensitive or irreversible shortcut detected: '{chord}'"),
                    require_biometric: norm_chord == "primary+shift+backspace",
                };
            }
            if matches!(norm_chord.as_str(), "primary+enter" | "alt+enter")
                && !effective_preconfirmed_messaging
            {
                return SafetyVerdict::RequireConfirmation {
                    reason: format!("Submission shortcut requires confirmation: '{chord}'"),
                    require_biometric: false,
                };
            }
            if norm_chord == "enter"
                && resolved_el.is_some_and(element_is_enter_to_send_composer)
                && !effective_preconfirmed_messaging
            {
                return SafetyVerdict::RequireConfirmation {
                    reason: format!(
                        "Return/Enter inside message composer requires confirmation: '{}'",
                        resolved_el.map(|e| e.label.as_str()).unwrap_or(chord)
                    ),
                    require_biometric: false,
                };
            }
            if matches!(norm_chord.as_str(), "enter" | "space") {
                is_enter_or_space_activation = true;
            }
        }

        // Check clicked (or `Enter`/`Space`-activated focused) UI button label AND pre-redaction `#risk=` metadata (`P0-06` + `P0-E`)
        let is_non_activating_key_cmd = matches!(
            cmd,
            DslCommand::Hotkey { .. }
                | DslCommand::Press { .. }
                | DslCommand::Text { .. }
                | DslCommand::Type { .. }
                | DslCommand::PasteTsv { .. }
        ) && !is_enter_or_space_activation;
        if !is_non_activating_key_cmd
            && let Some(el) = resolved_el
            && let Some(risk_tag) = extract_ax_risk_tag(&el.native_hash)
        {
            match risk_tag {
                "financial_or_cred" => {
                    return SafetyVerdict::RequireConfirmation {
                        reason: format!(
                            "Sensitive financial or credential control detected: '{}'",
                            el.label
                        ),
                        require_biometric: true,
                    };
                }
                "destructive" | "publish" | "submit_form" => {
                    return SafetyVerdict::RequireConfirmation {
                        reason: format!(
                            "Sensitive or irreversible action detected: '{}'",
                            el.label
                        ),
                        require_biometric: false,
                    };
                }
                "send_email" | "send_dm" | "send_inmail" | "send_outreach" | "send_message"
                    if !effective_preconfirmed_messaging =>
                {
                    return SafetyVerdict::RequireConfirmation {
                        reason: format!(
                            "Messaging submission requires confirmation: '{}'",
                            el.label
                        ),
                        require_biometric: false,
                    };
                }
                _ => {}
            }
        }

        let candidate_text = if is_non_activating_key_cmd {
            None
        } else {
            resolved_el.map(|e| e.label.as_str())
        };

        if let Some(txt) = candidate_text
            && !safe_cancel_button_regex().is_match(txt.trim())
        {
            let low = txt.to_ascii_lowercase();
            let is_always_confirm = always_confirm_destructive_regex().is_match(txt);
            let is_publish = low.contains("publish");
            let is_generic_submit = low.contains("submit") && !low.contains("send");
            let is_messaging = messaging_submission_regex().is_match(txt);
            if is_always_confirm
                || is_publish
                || is_generic_submit
                || (is_messaging && !effective_preconfirmed_messaging)
            {
                let financial_or_cred = low.contains("pay")
                    || low.contains("purchase")
                    || low.contains("buy")
                    || low.contains("checkout")
                    || low.contains("wire")
                    || low.contains("transfer")
                    || low.contains("delete forever")
                    || low.contains("rm -rf");
                return SafetyVerdict::RequireConfirmation {
                    reason: format!("Sensitive or irreversible action detected: '{txt}'"),
                    require_biometric: financial_or_cred,
                };
            }
        }

        if s1_score.irreversible_risk_prob >= self.risk_confirm_threshold {
            return SafetyVerdict::RequireConfirmation {
                reason: format!(
                    "System-1 flagged irreversible risk ({:.0}%)",
                    s1_score.irreversible_risk_prob * 100.0
                ),
                require_biometric: s1_score.irreversible_risk_prob >= 0.75,
            };
        }

        if s1_score.abstained
            || s1_score.target_confidence_prob < self.min_confidence_without_confirm
        {
            return SafetyVerdict::RequireConfirmation {
                reason: format!(
                    "Low target confidence ({:.0}%); pausing before fast click",
                    s1_score.target_confidence_prob * 100.0
                ),
                require_biometric: false,
            };
        }

        SafetyVerdict::Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_otps_tokens_and_emails_from_ax_labels() {
        assert_eq!(scrub_ax_label("Apply Changes"), "Apply Changes");
        assert_eq!(
            scrub_ax_label("Verification code: 482 910"),
            "[redacted-sensitive-label]"
        );
        assert_eq!(
            scrub_ax_label("sk-proj-abc1234567890"),
            "[redacted-sensitive-label]"
        );
        assert_eq!(
            scrub_ax_label("user@example.com"),
            "[redacted-sensitive-label]"
        );
    }

    #[test]
    fn safety_gate_allows_benign_chess_move_but_catches_delete_and_blocks_password() {
        let gate = SafetyGate::default();
        let chess_sq = AxElement {
            id: "e9".into(),
            native_hash: "e4".into(),
            role: "button".into(),
            label: "Square e4".into(),
            norm_center: (520, 480),
            rect_px: crate::platform::RectPx {
                x: 500,
                y: 450,
                width: 40,
                height: 40,
            },
            is_password: false,
            is_enabled: true,
            window_id: 1,
        };
        let click = DslCommand::Click {
            target: Some(TargetSpec::ElementRef { id: "e9".into() }),
        };
        assert_eq!(
            gate.evaluate(
                &click,
                Some(&chess_sq),
                false,
                &SystemOneSafetyScore::default()
            ),
            SafetyVerdict::Allow
        );

        let mut delete_btn = chess_sq.clone();
        delete_btn.label = "Delete Forever".into();
        assert!(matches!(
            gate.evaluate(
                &click,
                Some(&delete_btn),
                false,
                &SystemOneSafetyScore::default()
            ),
            SafetyVerdict::RequireConfirmation {
                require_biometric: true,
                ..
            }
        ));

        let mut pw_field = chess_sq;
        pw_field.is_password = true;
        assert!(matches!(
            gate.evaluate(
                &click,
                Some(&pw_field),
                false,
                &SystemOneSafetyScore::default()
            ),
            SafetyVerdict::BlockHard { .. }
        ));
    }

    #[test]
    fn visual_progress_requires_two_verified_disjoint_locations_of_the_same_colour() {
        use crate::platform::RectPx;
        let mut breaker = NoOpLoopBreaker::default();
        let sig = ActionSignature("click:17:pad".to_owned());
        let hash = [9u8; 32];
        let patch = |x, y, color_key| VerifiedSquare {
            color_key,
            bounds: RectPx {
                x,
                y,
                width: 20,
                height: 20,
            },
        };
        let first = patch(40, 15, 1);
        let moved = patch(60, 15, 1);
        breaker.record_observed(Some(sig.clone()), hash, Some(first));
        for current in [
            None,
            Some(first),
            Some(patch(41, 15, 1)),
            Some(patch(59, 34, 1)),
            Some(patch(80, 45, 2)),
            Some(VerifiedSquare {
                bounds: RectPx {
                    width: 0,
                    ..moved.bounds
                },
                ..moved
            }),
        ] {
            assert!(breaker.check_observed(Some(&sig), hash, current).is_err());
        }
        for current in [moved, patch(40, 35, 1), patch(20, 15, 1), patch(40, -5, 1)] {
            assert!(
                breaker
                    .check_observed(Some(&sig), hash, Some(current))
                    .is_ok()
            );
        }
        // A check alone is not a dispatch, so the first target is still blocked.
        assert!(
            breaker
                .check_observed(Some(&sig), hash, Some(first))
                .is_err()
        );
        breaker.record_observed(Some(sig.clone()), hash, Some(moved));
        assert!(
            breaker
                .check_observed(Some(&sig), hash, Some(moved))
                .is_err()
        );
        assert!(breaker.check(Some(&sig), hash).is_err());
        breaker.record(Some(sig.clone()), hash);
        assert!(
            breaker
                .check_observed(Some(&sig), hash, Some(first))
                .is_err()
        );
        breaker.reset();
        assert!(
            breaker
                .check_observed(Some(&sig), hash, Some(first))
                .is_ok()
        );
    }

    #[test]
    fn noop_loop_breaker_halts_identical_action_on_unchanged_frame() {
        let mut breaker = NoOpLoopBreaker::default();
        let cmd = DslCommand::Scroll { dy: 600, dx: 0 };
        let sig = ActionSignature::from_command(&cmd, None);
        assert!(breaker.check_and_record(sig.clone(), [7u8; 32]).is_ok());
        assert!(breaker.check_and_record(sig.clone(), [7u8; 32]).is_err());
        assert!(breaker.check_and_record(sig, [8u8; 32]).is_ok());
    }
}
