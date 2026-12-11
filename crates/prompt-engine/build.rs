use std::env;
use std::fs;
use std::path::PathBuf;

const PLACEHOLDER_SHA256: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=COMFYVIEW_EMBEDDED_MANIFEST_PATH");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR must be set by Cargo"));
    let out_file = out_dir.join("embedded_manifest.json");
    let pkg_ver = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION must be set by Cargo");

    let manifest_json = match env::var("COMFYVIEW_EMBEDDED_MANIFEST_PATH") {
        Ok(raw_path) if !raw_path.trim().is_empty() => {
            let trimmed = raw_path.trim();
            println!("cargo:rerun-if-changed={trimmed}");
            let path = PathBuf::from(trimmed);
            let content = fs::read_to_string(&path).unwrap_or_else(|e| {
                panic!(
                    "COMFYVIEW_EMBEDDED_MANIFEST_PATH points to unreadable file `{}`: {e}",
                    path.display()
                )
            });
            validate_release_manifest_json(&content, &path);
            content
        }
        _ => generate_dev_fallback_manifest(&pkg_ver),
    };

    fs::write(&out_file, manifest_json).unwrap_or_else(|e| {
        panic!(
            "Failed to write embedded manifest to `{}`: {e}",
            out_file.display()
        )
    });
}

fn generate_dev_fallback_manifest(ver: &str) -> String {
    format!(
        r#"{{
  "version": "{ver}",
  "base_pack": {{
    "id": "ai-composer-base-pack",
    "label": "Danbooru Base Model + Tag Dictionary + Worker Scripts",
    "total_bytes": 52428800,
    "sha256": "{PLACEHOLDER_SHA256}",
    "shards": [
      {{
        "file_name": "ai-composer-base-pack-v{ver}.zip",
        "size_bytes": 52428800,
        "sha256": "{PLACEHOLDER_SHA256}"
      }}
    ]
  }},
  "runtime_cpu": {{
    "id": "ai-composer-runtime-cpu",
    "label": "Lightweight CPU-Only Runtime",
    "total_bytes": 157286400,
    "sha256": "{PLACEHOLDER_SHA256}",
    "shards": [
      {{
        "file_name": "ai-composer-runtime-cpu-v{ver}.zip",
        "size_bytes": 157286400,
        "sha256": "{PLACEHOLDER_SHA256}"
      }}
    ]
  }},
  "runtime_cuda": {{
    "id": "ai-composer-runtime-cuda",
    "label": "CUDA GPU + CPU Fallback Runtime",
    "total_bytes": 1503238554,
    "sha256": "{PLACEHOLDER_SHA256}",
    "shards": [
      {{
        "file_name": "ai-composer-runtime-cuda-v{ver}.zip",
        "size_bytes": 1503238554,
        "sha256": "{PLACEHOLDER_SHA256}"
      }}
    ]
  }}
}}
"#
    )
}

fn validate_release_manifest_json(content: &str, path: &std::path::Path) {
    let mut parser = JsonValidator::new(content.as_bytes());
    let top_keys = parser.parse_top_level_object().unwrap_or_else(|err| {
        panic!(
            "COMFYVIEW_EMBEDDED_MANIFEST_PATH `{}` is not valid JSON: {err}",
            path.display()
        )
    });
    for req in ["version", "base_pack", "runtime_cpu", "runtime_cuda"] {
        if !top_keys.iter().any(|k| k == req) {
            panic!(
                "COMFYVIEW_EMBEDDED_MANIFEST_PATH `{}` is missing required key `{req}`",
                path.display()
            );
        }
    }
    if content.contains(PLACEHOLDER_SHA256) {
        panic!(
            "COMFYVIEW_EMBEDDED_MANIFEST_PATH `{}` contains placeholder all-zero SHA-256 digests (`{PLACEHOLDER_SHA256}`); \
             generate real SHA-256 digests with `scripts/build_ai_composer_packs.py write-manifest` before building a release binary.",
            path.display()
        );
    }
}

/// Minimal strict RFC 8259 JSON syntax validator (std-only, zero build-dependencies).
struct JsonValidator<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonValidator<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_top_level_object(&mut self) -> Result<Vec<String>, String> {
        // Strip optional UTF-8 BOM.
        if self.bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            self.pos = 3;
        }
        self.skip_ws();
        let keys = self.parse_object(true)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(format!("trailing bytes at offset {}", self.pos));
        }
        Ok(keys)
    }

    fn parse_value(&mut self) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => {
                let _ = self.parse_object(false)?;
                Ok(())
            }
            Some(b'[') => self.parse_array(),
            Some(b'"') => {
                let _ = self.parse_string()?;
                Ok(())
            }
            Some(b't') => self.expect_literal(b"true"),
            Some(b'f') => self.expect_literal(b"false"),
            Some(b'n') => self.expect_literal(b"null"),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(ch) => Err(format!("unexpected byte 0x{ch:02x} at offset {}", self.pos)),
            None => Err("unexpected end of JSON input".to_string()),
        }
    }

    fn parse_object(&mut self, collect_keys: bool) -> Result<Vec<String>, String> {
        if self.peek() != Some(b'{') {
            return Err(format!("expected '{{' at offset {}", self.pos));
        }
        self.pos += 1;
        self.skip_ws();
        let mut keys = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(keys);
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            if collect_keys {
                keys.push(key);
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at offset {}", self.pos));
            }
            self.pos += 1;
            self.parse_value()?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(keys);
                }
                _ => return Err(format!("expected ',' or '}}' at offset {}", self.pos)),
            }
        }
    }

    fn parse_array(&mut self) -> Result<(), String> {
        self.pos += 1; // '['
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.parse_value()?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(format!("expected ',' or ']' at offset {}", self.pos)),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected '\"' at offset {}", self.pos));
        }
        self.pos += 1;
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            match b {
                b'"' => {
                    let s = String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned();
                    self.pos += 1;
                    return Ok(s);
                }
                b'\\' => {
                    self.pos += 1;
                    if self.pos >= self.bytes.len() {
                        return Err("unterminated string escape".to_string());
                    }
                    match self.bytes[self.pos] {
                        b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {
                            self.pos += 1;
                        }
                        b'u' => {
                            if self.pos + 4 >= self.bytes.len() {
                                return Err("truncated \\uXXXX escape".to_string());
                            }
                            for &h in &self.bytes[self.pos + 1..self.pos + 5] {
                                if !h.is_ascii_hexdigit() {
                                    return Err(format!(
                                        "invalid hex digit in \\u escape at offset {}",
                                        self.pos
                                    ));
                                }
                            }
                            self.pos += 5;
                        }
                        other => {
                            return Err(format!(
                                "invalid escape byte 0x{other:02x} at offset {}",
                                self.pos
                            ));
                        }
                    }
                }
                0x00..=0x1F => {
                    return Err(format!(
                        "unescaped control byte 0x{b:02x} in string at offset {}",
                        self.pos
                    ));
                }
                _ => self.pos += 1,
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_number(&mut self) -> Result<(), String> {
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at offset {}", self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid fractional number at offset {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid exponent at offset {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(())
    }

    fn expect_literal(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("invalid literal at offset {}", self.pos))
        }
    }
}
