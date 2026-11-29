//! Provenance of a user message (`metadata.origin`), with read-only legacy fallbacks for
//! automation prompts and cross-session forwards already in existing session databases.

use serde_json::Value;

/// Where a user message came from when it was not typed directly in this session's composer.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    Session { session_id: String },
    Automation { automation_id: String, name: Option<String>, run: Option<u64> },
    Voice { label: Option<String>, transcript: Option<String> },
    External { label: String, url: Option<String> },
}

impl Origin {
    /// Parses message provenance from `metadata.origin`, falling back to legacy
    /// `metadata.automation` and `metadata["anomaly.session"].originSessionID`.
    pub fn parse(metadata: &Value, _raw_text: &str) -> Option<Origin> {
        if let Some(o) = metadata.get("origin").filter(|v| v.is_object())
            && let Some(parsed) = parse_origin(o, metadata)
        {
            return Some(parsed);
        }
        if let Some(auto) = metadata.get("automation").filter(|v| v.is_object())
            && let Some(automation_id) = non_empty(&auto["id"])
        {
            return Some(Origin::Automation {
                automation_id,
                name: non_empty(&auto["name"]),
                run: auto["run"].as_u64(),
            });
        }
        if let Some(session_id) = non_empty(&metadata["anomaly.session"]["originSessionID"]) {
            return Some(Origin::Session { session_id });
        }
        None
    }

    /// Whether this origin renders as a left-aligned incoming/triggered card rather than the
    /// user's own right-aligned speech bubble.
    pub fn is_incoming(&self) -> bool {
        !matches!(self, Self::Voice { .. })
    }
}

fn parse_origin(o: &Value, metadata: &Value) -> Option<Origin> {
    match o["type"].as_str()? {
        "session" => Some(Origin::Session { session_id: non_empty(&o["sessionID"])? }),
        "automation" => Some(Origin::Automation {
            automation_id: non_empty(&o["automationID"])?,
            name: non_empty(&metadata["automation"]["name"]),
            run: o["run"].as_u64(),
        }),
        "voice" => Some(Origin::Voice {
            label: non_empty(&o["label"]),
            transcript: non_empty_raw(&o["transcript"]),
        }),
        "external" => Some(Origin::External {
            label: non_empty(&o["label"])?,
            url: safe_url(&o["url"]),
        }),
        _ => None,
    }
}

fn non_empty(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn non_empty_raw(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned)
}

/// Accepts only `http://` and `https://` URLs with a non-empty host and no whitespace/control
/// characters (never `javascript:`, `file:`, or `data:`).
fn safe_url(v: &Value) -> Option<String> {
    let raw = v.as_str()?.trim();
    let rest = raw
        .get(..8)
        .filter(|p| p.eq_ignore_ascii_case("https://"))
        .map(|_| &raw[8..])
        .or_else(|| raw.get(..7).filter(|p| p.eq_ignore_ascii_case("http://")).map(|_| &raw[7..]))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(raw.to_owned())
}
