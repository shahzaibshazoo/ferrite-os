//! Ferrite OS local AI CLI (`ai`).
#![no_std]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use fe_ai::chat::{ChatMessage, ChatTemplate, Role, format_chat};
use fe_ai::gguf::GgufFile;
use fe_ai::sampler::SampleParams;
use fe_ai::transformer::TransformerModel;
use fe_ai::vision::VisionModel;
use fe_ulib::fs;
use fe_ulib::io::{Read, Write};
use fe_ulib::net::TcpStream;

pub const DEFAULT_HOST: &str = "127.0.0.1:11434";

pub struct CliOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CliOutput {
    fn ok(stdout: String) -> Self {
        Self {
            code: 0,
            stdout,
            stderr: String::new(),
        }
    }
    fn err(code: i32, stderr: String) -> Self {
        Self {
            code,
            stdout: String::new(),
            stderr,
        }
    }
}

pub fn inspect_gguf_bytes(raw: &[u8]) -> Result<String, fe_ai::AiError> {
    let gguf = GgufFile::parse(raw)?;
    let mut total_bytes: usize = 0;
    for t in &gguf.tensors {
        total_bytes = total_bytes.saturating_add(t.byte_size);
    }
    let name = gguf
        .metadata
        .get("general.name")
        .and_then(|v| v.as_str())
        .unwrap_or("(unnamed)");
    let arch = gguf.architecture();
    let vocab = gguf
        .metadata
        .get("tokenizer.ggml.tokens")
        .and_then(|v| v.as_str_array())
        .map(|v| v.len())
        .unwrap_or(0);
    Ok(format!(
        "GGUF v{}\nName:         {}\nArchitecture: {}\nMetadata KVs: {}\nTensors:      {}\nVocab size:   {}\nWeight bytes: {}\n",
        gguf.version,
        name,
        arch,
        gguf.metadata.len(),
        gguf.tensors.len(),
        vocab,
        total_bytes
    ))
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn http_call(host: &str, method: &str, path: &str, body: Option<&str>) -> Result<String, String> {
    let mut stream = TcpStream::connect(host).map_err(|e| format!("connect {host}: {e}"))?;
    let req = if let Some(b) = body {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
            b.len()
        )
    } else {
        format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
    };
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write: {e}"))?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) => return Err(format!("read: {e}")),
        }
    }
    let text = String::from_utf8_lossy(&raw).to_string();
    if let Some(idx) = text.find("\r\n\r\n") {
        Ok(text[idx + 4..].to_string())
    } else {
        Ok(text)
    }
}

pub fn run_cli(args: &[String]) -> CliOutput {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        return CliOutput::ok(
            "Usage:\n  ai status [--host ADDR]\n  ai models [--host ADDR]\n  ai inspect <model.gguf>\n  ai ask <prompt> [--model FILE.gguf] [--max-tokens N] [--temp F] [--threads N] [--host ADDR]\n  ai classify <image.png> [--top-k N]\n"
                .to_string(),
        );
    }

    match args[0].as_str() {
        "status" => {
            let host = opt_value(&args[1..], "--host").unwrap_or(DEFAULT_HOST);
            match http_call(host, "GET", "/health", None) {
                Ok(body) => CliOutput::ok(format!("{body}\n")),
                Err(e) => CliOutput::err(1, format!("ai: {e}\n")),
            }
        }
        "models" => {
            let host = opt_value(&args[1..], "--host").unwrap_or(DEFAULT_HOST);
            match http_call(host, "GET", "/v1/models", None) {
                Ok(body) => CliOutput::ok(format!("{body}\n")),
                Err(e) => CliOutput::err(1, format!("ai: {e}\n")),
            }
        }
        "inspect" => {
            if args.len() != 2 {
                return CliOutput::err(2, "Usage: ai inspect <model.gguf>\n".to_string());
            }
            let bytes = match fs::read(&args[1]) {
                Ok(b) => b,
                Err(e) => return CliOutput::err(1, format!("ai: read {}: {e}\n", args[1])),
            };
            match inspect_gguf_bytes(&bytes) {
                Ok(summary) => CliOutput::ok(summary),
                Err(e) => CliOutput::err(1, format!("ai: {e}\n")),
            }
        }
        "ask" => {
            let mut prompt_parts = Vec::new();
            let mut model_path: Option<String> = None;
            let mut host = String::from(DEFAULT_HOST);
            let mut max_tokens: usize = 64;
            let mut temperature: f32 = 0.7;
            let mut threads: usize = 2;

            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--model" if i + 1 < args.len() => {
                        model_path = Some(args[i + 1].clone());
                        i += 2;
                    }
                    "--host" if i + 1 < args.len() => {
                        host = args[i + 1].clone();
                        i += 2;
                    }
                    "--max-tokens" if i + 1 < args.len() => {
                        max_tokens = args[i + 1].parse().unwrap_or(64);
                        i += 2;
                    }
                    "--temp" if i + 1 < args.len() => {
                        temperature = args[i + 1].parse().unwrap_or(0.7);
                        i += 2;
                    }
                    "--threads" if i + 1 < args.len() => {
                        threads = args[i + 1].parse().unwrap_or(2);
                        i += 2;
                    }
                    tok => {
                        prompt_parts.push(tok.to_string());
                        i += 1;
                    }
                }
            }
            let prompt = prompt_parts.join(" ");
            if prompt.is_empty() {
                return CliOutput::err(2, "ai: prompt cannot be empty\n".to_string());
            }

            if let Some(mp) = model_path {
                let bytes = match fs::read(&mp) {
                    Ok(b) => b,
                    Err(e) => return CliOutput::err(1, format!("ai: read {mp}: {e}\n")),
                };
                let model = match TransformerModel::from_gguf_bytes(&bytes) {
                    Ok(m) => m,
                    Err(e) => return CliOutput::err(1, format!("ai: load {mp}: {e}\n")),
                };
                let formatted = format_chat(
                    ChatTemplate::ChatMl,
                    &[ChatMessage {
                        role: Role::User,
                        content: prompt,
                    }],
                );
                let params = SampleParams {
                    temperature,
                    ..SampleParams::default()
                };
                match model.generate(&formatted, max_tokens, params, threads) {
                    Ok((text, _)) => CliOutput::ok(format!("{text}\n")),
                    Err(e) => CliOutput::err(1, format!("ai: {e}\n")),
                }
            } else {
                let body = format!(
                    "{{\"message\":\"{}\",\"max_tokens\":{},\"temperature\":{:.3}}}",
                    json_escape(&prompt),
                    max_tokens,
                    temperature
                );
                match http_call(&host, "POST", "/v1/chat/completions", Some(&body)) {
                    Ok(resp) => CliOutput::ok(format!("{resp}\n")),
                    Err(e) => CliOutput::err(1, format!("ai: {e}\n")),
                }
            }
        }
        "classify" => {
            if args.len() < 2 {
                return CliOutput::err(2, "Usage: ai classify <image> [--top-k N]\n".to_string());
            }
            let top_k: usize = opt_value(&args[2..], "--top-k")
                .and_then(|s| s.parse().ok())
                .unwrap_or(3);
            let bytes = match fs::read(&args[1]) {
                Ok(b) => b,
                Err(e) => return CliOutput::err(1, format!("ai: read {}: {e}\n", args[1])),
            };
            let img = match fe_image::decode(&bytes, &fe_image::Limits::default()) {
                Ok(dec) => dec.image,
                Err(e) => return CliOutput::err(1, format!("ai: decode {}: {e}\n", args[1])),
            };
            let mut rgb = Vec::with_capacity((img.width as usize) * (img.height as usize) * 3);
            for &px in &img.pixels {
                rgb.push(((px >> 16) & 0xff) as u8);
                rgb.push(((px >> 8) & 0xff) as u8);
                rgb.push((px & 0xff) as u8);
            }
            let model = VisionModel::rgb_detector_builtin();
            match model.classify_rgb(&rgb, img.width as usize, img.height as usize, top_k) {
                Ok(preds) => {
                    let mut out = String::new();
                    for p in preds {
                        out.push_str(&format!("{:<12} {:.2}%\n", p.label, p.probability * 100.0));
                    }
                    CliOutput::ok(out)
                }
                Err(e) => CliOutput::err(1, format!("ai: {e}\n")),
            }
        }
        other => CliOutput::err(2, format!("ai: unknown subcommand '{other}'\n")),
    }
}

fn opt_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let mut i = 0;
    while i + 1 < args.len() {
        if args[i] == flag {
            return Some(args[i + 1].as_str());
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ai::transformer::build_tiny_test_gguf;

    #[test]
    fn ai_inspect_and_offline_ask_work() {
        let gguf = build_tiny_test_gguf().unwrap();
        let summary = inspect_gguf_bytes(&gguf).unwrap();
        assert!(summary.contains("GGUF v3"));
        assert!(summary.contains("ferrite-tiny-test"));
        assert!(summary.contains("Architecture: llama"));
    }
}
