//! Ferrite OS local AI inference daemon (`aid`) request router and JSON codec.
//!
//! Serves `/health`, `/v1/models`, `/v1/completions`, `/v1/chat/completions`, and
//! `/v1/classify` strictly on loopback (`127.0.0.1`) and local socket `aid`.
#![no_std]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use fe_ai::chat::{ChatMessage, ChatTemplate, Role, format_chat};
use fe_ai::sampler::SampleParams;
use fe_ai::transformer::TransformerModel;
use fe_ai::vision::VisionModel;
use fe_ulib::fs;

pub const DEFAULT_PORT: u16 = 11434;
pub const DEFAULT_MODELS_DIR: &str = "/var/lib/aid/models";
pub const LOCAL_SOCKET_NAME: &str = "aid";

pub struct AidState {
    pub models_dir: String,
    pub loaded_name: Option<String>,
    pub model: Option<TransformerModel>,
    pub vision: VisionModel,
    pub threads: usize,
}

impl AidState {
    pub fn new(models_dir: String, threads: usize) -> Self {
        Self {
            models_dir,
            loaded_name: None,
            model: None,
            vision: VisionModel::rgb_detector_builtin(),
            threads: threads.clamp(1, 4),
        }
    }

    pub fn load_gguf_bytes(&mut self, name: String, raw: &[u8]) -> Result<(), fe_ai::AiError> {
        let model = TransformerModel::from_gguf_bytes(raw)?;
        self.model = Some(model);
        self.loaded_name = Some(name);
        Ok(())
    }

    pub fn load_gguf_file(&mut self, path: &str) -> Result<(), String> {
        let bytes = fs::read(path).map_err(|e| format!("read {path}: {e}"))?;
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        self.load_gguf_bytes(name, &bytes)
            .map_err(|e| format!("load {path}: {e}"))
    }

    pub fn discover_models(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.models_dir) {
            for ent in entries.flatten() {
                let n = ent.file_name();
                if n.ends_with(".gguf") {
                    names.push(n);
                }
            }
        }
        names.sort();
        names
    }
}

/// Minimal parsed HTTP/1.1 request.
#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub body: String,
}

pub fn parse_http_request(raw: &[u8]) -> Option<HttpRequest> {
    let text = core::str::from_utf8(raw).ok()?;
    let (head, body) = if let Some(idx) = text.find("\r\n\r\n") {
        (&text[..idx], &text[idx + 4..])
    } else if let Some(idx) = text.find("\n\n") {
        (&text[..idx], &text[idx + 2..])
    } else {
        (text, "")
    };
    let first = head.lines().next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    Some(HttpRequest {
        method,
        path,
        body: body.to_string(),
    })
}

pub fn http_json_response(status: u16, reason: &str, body: &str) -> Vec<u8> {
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    resp.into_bytes()
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Extract a string value `"key":"value"` from a flat JSON object body.
pub fn json_get_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = json.find(&needle)?;
    let rest = &json[pos + needle.len()..];
    let colon = rest.find(':')?;
    let mut chars = rest[colon + 1..].trim_start().chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut esc = false;
    for ch in chars {
        if esc {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => out.push(other),
            }
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

/// Extract a numeric value `"key":123.4` from a flat JSON object body.
pub fn json_get_f32(json: &str, key: &str) -> Option<f32> {
    let needle = format!("\"{key}\"");
    let pos = json.find(&needle)?;
    let rest = &json[pos + needle.len()..];
    let colon = rest.find(':')?;
    let trimmed = rest[colon + 1..].trim_start();
    let end = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != '-' && c != '+')
        .unwrap_or(trimmed.len());
    trimmed[..end].parse::<f32>().ok()
}

pub fn handle_http_bytes(state: &AidState, raw: &[u8]) -> Vec<u8> {
    let Some(req) = parse_http_request(raw) else {
        return http_json_response(400, "Bad Request", "{\"error\":\"malformed http request\"}");
    };
    handle_request(state, &req)
}

pub fn handle_request(state: &AidState, req: &HttpRequest) -> Vec<u8> {
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/health") => {
            let loaded = state
                .loaded_name
                .as_deref()
                .map(|n| format!("\"{}\"", json_escape(n)))
                .unwrap_or_else(|| String::from("null"));
            let body = format!(
                "{{\"status\":\"ok\",\"loaded_model\":{loaded},\"threads\":{}}}",
                state.threads
            );
            http_json_response(200, "OK", &body)
        }
        ("GET", "/v1/models") => {
            let mut list = state.discover_models();
            if let Some(loaded) = &state.loaded_name
                && !list.contains(loaded)
            {
                list.push(loaded.clone());
            }
            let items: Vec<String> = list
                .iter()
                .map(|m| format!("\"{}\"", json_escape(m)))
                .collect();
            let loaded = state
                .loaded_name
                .as_deref()
                .map(|n| format!("\"{}\"", json_escape(n)))
                .unwrap_or_else(|| String::from("null"));
            let body = format!("{{\"models\":[{}],\"loaded\":{loaded}}}", items.join(","));
            http_json_response(200, "OK", &body)
        }
        ("POST", "/v1/completions") => {
            let Some(model) = &state.model else {
                return http_json_response(
                    503,
                    "Service Unavailable",
                    "{\"error\":\"no GGUF model loaded\"}",
                );
            };
            let Some(prompt) = json_get_string(&req.body, "prompt") else {
                return http_json_response(
                    400,
                    "Bad Request",
                    "{\"error\":\"missing prompt field\"}",
                );
            };
            let max_tokens = json_get_f32(&req.body, "max_tokens")
                .map(|v| (v as usize).clamp(1, 512))
                .unwrap_or(64);
            let temperature = json_get_f32(&req.body, "temperature").unwrap_or(0.7);
            let params = SampleParams {
                temperature,
                ..SampleParams::default()
            };
            match model.generate(&prompt, max_tokens, params, state.threads) {
                Ok((text, ids)) => {
                    let body = format!(
                        "{{\"text\":\"{}\",\"tokens\":{}}}",
                        json_escape(&text),
                        ids.len()
                    );
                    http_json_response(200, "OK", &body)
                }
                Err(e) => http_json_response(
                    500,
                    "Internal Server Error",
                    &format!("{{\"error\":\"{}\"}}", json_escape(&format!("{e}"))),
                ),
            }
        }
        ("POST", "/v1/chat/completions") => {
            let Some(model) = &state.model else {
                return http_json_response(
                    503,
                    "Service Unavailable",
                    "{\"error\":\"no GGUF model loaded\"}",
                );
            };
            let Some(user_msg) = json_get_string(&req.body, "message")
                .or_else(|| json_get_string(&req.body, "content"))
            else {
                return http_json_response(
                    400,
                    "Bad Request",
                    "{\"error\":\"missing message field\"}",
                );
            };
            let system_msg = json_get_string(&req.body, "system");
            let mut msgs = Vec::new();
            if let Some(sys) = system_msg {
                msgs.push(ChatMessage {
                    role: Role::System,
                    content: sys,
                });
            }
            msgs.push(ChatMessage {
                role: Role::User,
                content: user_msg,
            });
            let prompt = format_chat(ChatTemplate::ChatMl, &msgs);
            let max_tokens = json_get_f32(&req.body, "max_tokens")
                .map(|v| (v as usize).clamp(1, 512))
                .unwrap_or(64);
            let temperature = json_get_f32(&req.body, "temperature").unwrap_or(0.7);
            let params = SampleParams {
                temperature,
                ..SampleParams::default()
            };
            match model.generate(&prompt, max_tokens, params, state.threads) {
                Ok((reply, ids)) => {
                    let body = format!(
                        "{{\"reply\":\"{}\",\"tokens\":{}}}",
                        json_escape(&reply),
                        ids.len()
                    );
                    http_json_response(200, "OK", &body)
                }
                Err(e) => http_json_response(
                    500,
                    "Internal Server Error",
                    &format!("{{\"error\":\"{}\"}}", json_escape(&format!("{e}"))),
                ),
            }
        }
        ("POST", "/v1/classify") => {
            let width = json_get_f32(&req.body, "width")
                .map(|v| v as usize)
                .unwrap_or(0);
            let height = json_get_f32(&req.body, "height")
                .map(|v| v as usize)
                .unwrap_or(0);
            let Some(rgb_hex) = json_get_string(&req.body, "rgb_hex") else {
                return http_json_response(
                    400,
                    "Bad Request",
                    "{\"error\":\"missing rgb_hex field\"}",
                );
            };
            let Some(rgb) = decode_hex(&rgb_hex) else {
                return http_json_response(400, "Bad Request", "{\"error\":\"invalid rgb_hex\"}");
            };
            let top_k = json_get_f32(&req.body, "top_k")
                .map(|v| (v as usize).clamp(1, 16))
                .unwrap_or(3);
            match state.vision.classify_rgb(&rgb, width, height, top_k) {
                Ok(preds) => {
                    let items: Vec<String> = preds
                        .iter()
                        .map(|p| {
                            format!(
                                "{{\"label\":\"{}\",\"probability\":{:.4}}}",
                                json_escape(&p.label),
                                p.probability
                            )
                        })
                        .collect();
                    http_json_response(
                        200,
                        "OK",
                        &format!("{{\"predictions\":[{}]}}", items.join(",")),
                    )
                }
                Err(e) => http_json_response(
                    400,
                    "Bad Request",
                    &format!("{{\"error\":\"{}\"}}", json_escape(&format!("{e}"))),
                ),
            }
        }
        _ => http_json_response(404, "Not Found", "{\"error\":\"unknown endpoint\"}"),
    }
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let pair = core::str::from_utf8(&bytes[i..i + 2]).ok()?;
        out.push(u8::from_str_radix(pair, 16).ok()?);
        i += 2;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ai::transformer::build_tiny_test_gguf;

    #[test]
    fn aid_endpoints_health_models_chat_and_classify() {
        let mut st = AidState::new(String::from("/nonexistent"), 2);
        // Without a model, completion returns 503.
        let r503 = handle_http_bytes(
            &st,
            b"POST /v1/completions HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n{\"prompt\":\"hi\"}",
        );
        let s503 = core::str::from_utf8(&r503).unwrap();
        assert!(s503.starts_with("HTTP/1.1 503"));

        // Load synthetic GGUF model and test health, models, completions, chat, classify.
        let gguf = build_tiny_test_gguf().unwrap();
        st.load_gguf_bytes(String::from("tiny.gguf"), &gguf)
            .unwrap();

        let rh = handle_http_bytes(&st, b"GET /health HTTP/1.1\r\n\r\n");
        let sh = core::str::from_utf8(&rh).unwrap();
        assert!(sh.contains("200 OK") && sh.contains("tiny.gguf"));

        let rm = handle_http_bytes(&st, b"GET /v1/models HTTP/1.1\r\n\r\n");
        let sm = core::str::from_utf8(&rm).unwrap();
        assert!(sm.contains("tiny.gguf"));

        let rc = handle_http_bytes(
            &st,
            b"POST /v1/chat/completions HTTP/1.1\r\n\r\n{\"message\":\"hi\",\"max_tokens\":3,\"temperature\":0}",
        );
        let sc = core::str::from_utf8(&rc).unwrap();
        assert!(sc.starts_with("HTTP/1.1 200 OK"));
        assert!(sc.contains("\"tokens\":3"));

        // 2x2 blue RGB image -> "0000ff" x 4
        let rv = handle_http_bytes(
            &st,
            b"POST /v1/classify HTTP/1.1\r\n\r\n{\"width\":2,\"height\":2,\"rgb_hex\":\"0000ff0000ff0000ff0000ff\"}",
        );
        let sv = core::str::from_utf8(&rv).unwrap();
        assert!(sv.starts_with("HTTP/1.1 200 OK"));
        assert!(sv.contains("\"label\":\"blue\""));
    }
}
