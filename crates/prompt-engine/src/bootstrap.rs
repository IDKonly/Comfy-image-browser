//! Pure-Rust on-demand GitHub Releases bootstrapper, offline `.zip` pack importer,
//! streaming RFC 6234 SHA-256, IEEE 802.3 CRC-32, and PKZIP (Store/Deflate/ZIP64) extractor.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::composer::ComposerConfig;
use crate::ml_bridge::{
    current_exe_dir, dev_fallback_env_disabled, dev_source_tree_exists, dev_workspace_tools_dir,
    has_worker_scripts, portable_runtime_python, resolve_command_on_path, venv_python,
    MlWorkerClient, MlWorkerConfig,
};
use crate::traits::{EngineError, ProgressSink};
use crate::v3_store;

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

const SHA256_INIT: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

/// Streaming RFC 6234 / NIST FIPS 180-4 SHA-256 hasher.
#[derive(Debug, Clone)]
pub struct Sha256Hasher {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256Hasher {
    pub fn new() -> Self {
        Self {
            state: SHA256_INIT,
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    #[inline]
    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, slot) in w.iter_mut().enumerate().take(16) {
            let j = i * 4;
            *slot = u32::from_be_bytes([block[j], block[j + 1], block[j + 2], block[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;

        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf = [0u8; 64];
            self.buf_len = 0;
        } else {
            for b in &mut self.buf[self.buf_len..56] {
                *b = 0;
            }
        }

        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn finalize_hex(self) -> String {
        let digest = self.finalize();
        let mut out = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }
}

/// Compute lowercase hex SHA-256 digest of an in-memory byte slice.
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut h = Sha256Hasher::new();
    h.update(data);
    h.finalize_hex()
}

/// Compute lowercase hex SHA-256 digest by streaming a file from disk.
pub fn sha256_file(path: &Path) -> Result<String, EngineError> {
    let mut file = BufReader::new(File::open(path)?);
    let mut hasher = Sha256Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            if c & 1 != 0 {
                c = 0xEDB8_8320 ^ (c >> 1);
            } else {
                c >>= 1;
            }
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = build_crc32_table();

/// Streaming IEEE 802.3 CRC-32 hasher.
#[derive(Debug, Clone)]
pub struct Crc32Hasher {
    crc: u32,
}

impl Default for Crc32Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32Hasher {
    pub fn new() -> Self {
        Self { crc: 0xFFFF_FFFF }
    }

    pub fn update(&mut self, data: &[u8]) {
        let mut c = self.crc;
        for &b in data {
            c = CRC32_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
        }
        self.crc = c;
    }

    pub fn finalize(self) -> u32 {
        !self.crc
    }
}

/// Compute IEEE 802.3 CRC-32 checksum of a byte slice.
pub fn crc32(data: &[u8]) -> u32 {
    let mut h = Crc32Hasher::new();
    h.update(data);
    h.finalize()
}

/// Validate a ZIP entry path and reject traversal, absolute paths, and Windows prefixes.
pub fn validate_zip_entry_path(raw: &str) -> Result<PathBuf, EngineError> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(EngineError::InvalidInput(
            "Unsafe ZIP entry path: empty or contains NUL byte".into(),
        ));
    }
    if raw.starts_with('/') || raw.starts_with('\\') || raw.contains(':') {
        return Err(EngineError::InvalidInput(format!(
            "Unsafe ZIP entry path (absolute or drive-prefixed): {raw}"
        )));
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') || normalized.starts_with("//") {
        return Err(EngineError::InvalidInput(format!(
            "Unsafe ZIP entry path (root-anchored): {raw}"
        )));
    }
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(PathBuf::new());
    }
    let mut rel = PathBuf::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.contains(':') {
            return Err(EngineError::InvalidInput(format!(
                "Unsafe ZIP entry path traversal rejected: {raw}"
            )));
        }
        rel.push(seg);
    }
    for comp in rel.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(EngineError::InvalidInput(format!(
                "Unsafe ZIP entry path component rejected: {raw}"
            )));
        }
    }
    Ok(rel)
}

const ZIP_SIG_LOCAL_HEADER: u32 = 0x0403_4b50;
const ZIP_SIG_CENTRAL_HEADER: u32 = 0x0201_4b50;
const ZIP_SIG_EOCD: u32 = 0x0605_4b50;
const ZIP_SIG_ZIP64_EOCD: u32 = 0x0606_4b50;
const ZIP_SIG_ZIP64_LOCATOR: u32 = 0x0706_4b50;

#[inline]
fn read_u16_le(slice: &[u8], off: usize) -> Result<u16, EngineError> {
    let bytes: [u8; 2] = slice
        .get(off..off + 2)
        .ok_or_else(|| EngineError::Metadata("Truncated ZIP archive (u16)".into()))?
        .try_into()
        .map_err(|_| EngineError::Metadata("Truncated ZIP archive (u16)".into()))?;
    Ok(u16::from_le_bytes(bytes))
}

#[inline]
fn read_u32_le(slice: &[u8], off: usize) -> Result<u32, EngineError> {
    let bytes: [u8; 4] = slice
        .get(off..off + 4)
        .ok_or_else(|| EngineError::Metadata("Truncated ZIP archive (u32)".into()))?
        .try_into()
        .map_err(|_| EngineError::Metadata("Truncated ZIP archive (u32)".into()))?;
    Ok(u32::from_le_bytes(bytes))
}

#[inline]
fn read_u64_le(slice: &[u8], off: usize) -> Result<u64, EngineError> {
    let bytes: [u8; 8] = slice
        .get(off..off + 8)
        .ok_or_else(|| EngineError::Metadata("Truncated ZIP archive (u64)".into()))?
        .try_into()
        .map_err(|_| EngineError::Metadata("Truncated ZIP archive (u64)".into()))?;
    Ok(u64::from_le_bytes(bytes))
}

struct CentralDirEntry {
    name: String,
    is_dir: bool,
    method: u16,
    crc32: u32,
    comp_size: u64,
    uncomp_size: u64,
    local_header_offset: u64,
}

fn find_central_directory(file: &mut File, file_len: u64) -> Result<(u64, u64, u64), EngineError> {
    if file_len < 22 {
        return Err(EngineError::Metadata("ZIP archive is too small".into()));
    }
    let tail_len = file_len.min(65_557) as usize;
    let tail_start = file_len - tail_len as u64;
    file.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)?;

    let mut eocd_pos_in_tail = None;
    for pos in (0..=tail_len - 22).rev() {
        if read_u32_le(&tail, pos)? == ZIP_SIG_EOCD {
            let comment_len = read_u16_le(&tail, pos + 20)? as usize;
            if pos + 22 + comment_len == tail_len {
                eocd_pos_in_tail = Some(pos);
                break;
            }
        }
    }
    let eocd_rel = eocd_pos_in_tail
        .ok_or_else(|| EngineError::Metadata("ZIP End of Central Directory not found".into()))?;
    let eocd_abs = tail_start + eocd_rel as u64;

    let mut total_entries = read_u16_le(&tail, eocd_rel + 10)? as u64;
    let mut cd_size = read_u32_le(&tail, eocd_rel + 12)? as u64;
    let mut cd_offset = read_u32_le(&tail, eocd_rel + 16)? as u64;

    let needs_zip64 = total_entries == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF;

    if needs_zip64 || eocd_abs >= 20 {
        if let Some(loc_abs) = eocd_abs.checked_sub(20) {
            file.seek(SeekFrom::Start(loc_abs))?;
            let mut loc = [0u8; 20];
            file.read_exact(&mut loc)?;
            if read_u32_le(&loc, 0)? == ZIP_SIG_ZIP64_LOCATOR {
                let z64_eocd_offset = read_u64_le(&loc, 8)?;
                if z64_eocd_offset + 56 > file_len {
                    return Err(EngineError::Metadata(
                        "Truncated ZIP64 End of Central Directory".into(),
                    ));
                }
                file.seek(SeekFrom::Start(z64_eocd_offset))?;
                let mut z64 = [0u8; 56];
                file.read_exact(&mut z64)?;
                if read_u32_le(&z64, 0)? != ZIP_SIG_ZIP64_EOCD {
                    return Err(EngineError::Metadata(
                        "Invalid ZIP64 End of Central Directory signature".into(),
                    ));
                }
                total_entries = read_u64_le(&z64, 32)?;
                cd_size = read_u64_le(&z64, 40)?;
                cd_offset = read_u64_le(&z64, 48)?;
            } else if needs_zip64 {
                return Err(EngineError::Metadata(
                    "ZIP64 sentinel present without ZIP64 EOCD locator".into(),
                ));
            }
        } else if needs_zip64 {
            return Err(EngineError::Metadata(
                "ZIP64 sentinel present in truncated archive".into(),
            ));
        }
    }

    if cd_offset.saturating_add(cd_size) > file_len {
        return Err(EngineError::Metadata(
            "ZIP Central Directory extends past end of file".into(),
        ));
    }

    Ok((cd_offset, cd_size, total_entries))
}

fn parse_zip64_extra(
    extra: &[u8],
    uncomp_size: &mut u64,
    comp_size: &mut u64,
    local_offset: &mut u64,
) -> Result<(), EngineError> {
    let mut pos = 0usize;
    while pos + 4 <= extra.len() {
        let header_id = read_u16_le(extra, pos)?;
        let data_size = read_u16_le(extra, pos + 2)? as usize;
        let data_start = pos + 4;
        let data_end = data_start.saturating_add(data_size);
        if data_end > extra.len() {
            return Err(EngineError::Metadata("Truncated ZIP extra field".into()));
        }
        if header_id == 0x0001 {
            let mut cur = data_start;
            if *uncomp_size == 0xFFFF_FFFF {
                *uncomp_size = read_u64_le(extra, cur)?;
                cur += 8;
            }
            if *comp_size == 0xFFFF_FFFF {
                *comp_size = read_u64_le(extra, cur)?;
                cur += 8;
            }
            if *local_offset == 0xFFFF_FFFF {
                *local_offset = read_u64_le(extra, cur)?;
            }
            return Ok(());
        }
        pos = data_end;
    }
    Ok(())
}

fn parse_central_directory_entries(
    file: &mut File,
    cd_offset: u64,
    cd_size: u64,
    expected_count: u64,
) -> Result<Vec<CentralDirEntry>, EngineError> {
    if cd_size > 128 * 1024 * 1024 {
        return Err(EngineError::Metadata(
            "ZIP Central Directory exceeds 128 MiB limit".into(),
        ));
    }
    file.seek(SeekFrom::Start(cd_offset))?;
    let mut cd_buf = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd_buf)?;

    let mut entries = Vec::with_capacity(expected_count.min(65_536) as usize);
    let mut pos = 0usize;
    while pos < cd_buf.len() {
        if pos + 46 > cd_buf.len() {
            return Err(EngineError::Metadata(
                "Truncated ZIP Central Directory entry".into(),
            ));
        }
        if read_u32_le(&cd_buf, pos)? != ZIP_SIG_CENTRAL_HEADER {
            return Err(EngineError::Metadata(
                "Invalid ZIP Central Directory header signature".into(),
            ));
        }
        let version_made_by = read_u16_le(&cd_buf, pos + 4)?;
        let flags = read_u16_le(&cd_buf, pos + 8)?;
        if flags & 0x0001 != 0 {
            return Err(EngineError::InvalidInput(
                "Encrypted ZIP entries are not supported".into(),
            ));
        }
        let method = read_u16_le(&cd_buf, pos + 10)?;
        let entry_crc = read_u32_le(&cd_buf, pos + 16)?;
        let mut comp_size = read_u32_le(&cd_buf, pos + 20)? as u64;
        let mut uncomp_size = read_u32_le(&cd_buf, pos + 24)? as u64;
        let name_len = read_u16_le(&cd_buf, pos + 28)? as usize;
        let extra_len = read_u16_le(&cd_buf, pos + 30)? as usize;
        let comment_len = read_u16_le(&cd_buf, pos + 32)? as usize;
        let ext_attrs = read_u32_le(&cd_buf, pos + 38)?;
        let mut local_header_offset = read_u32_le(&cd_buf, pos + 42)? as u64;

        let name_start = pos + 46;
        let name_end = name_start + name_len;
        let extra_end = name_end + extra_len;
        let next_pos = extra_end + comment_len;
        if next_pos > cd_buf.len() {
            return Err(EngineError::Metadata(
                "Truncated ZIP Central Directory variable fields".into(),
            ));
        }

        let name = String::from_utf8(cd_buf[name_start..name_end].to_vec()).map_err(|_| {
            EngineError::InvalidInput("Non-UTF8 ZIP entry filename rejected".into())
        })?;

        // Reject Unix symlinks (`S_IFLNK = 0o120000`) to prevent symlink-escape writes.
        let host_os = version_made_by >> 8;
        if host_os == 3 && ((ext_attrs >> 16) & 0o170000) == 0o120000 {
            return Err(EngineError::InvalidInput(format!(
                "Unsafe ZIP symlink entry rejected: {name}"
            )));
        }

        if extra_len > 0 {
            parse_zip64_extra(
                &cd_buf[name_end..extra_end],
                &mut uncomp_size,
                &mut comp_size,
                &mut local_header_offset,
            )?;
        }

        let is_dir = name.ends_with('/') || name.ends_with('\\');
        entries.push(CentralDirEntry {
            name,
            is_dir,
            method,
            crc32: entry_crc,
            comp_size,
            uncomp_size,
            local_header_offset,
        });
        pos = next_pos;
    }

    if entries.len() as u64 != expected_count {
        return Err(EngineError::Metadata(format!(
            "ZIP Central Directory entry count mismatch (expected {expected_count}, parsed {})",
            entries.len()
        )));
    }
    Ok(entries)
}

/// Extract a PKZIP archive (Store, Deflate, and ZIP64) into `dest_dir` with strict
/// path-traversal rejection and CRC-32 integrity verification.
pub fn extract_zip_to_dir(zip_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>, EngineError> {
    let mut file = File::open(zip_path)?;
    let file_len = file.metadata()?.len();
    let (cd_offset, cd_size, total_entries) = find_central_directory(&mut file, file_len)?;
    let entries = parse_central_directory_entries(&mut file, cd_offset, cd_size, total_entries)?;

    // Pre-validate every entry path before touching disk.
    let mut validated: Vec<(CentralDirEntry, PathBuf)> = Vec::with_capacity(entries.len());
    for entry in entries {
        let rel = validate_zip_entry_path(&entry.name)?;
        validated.push((entry, rel));
    }

    fs::create_dir_all(dest_dir)?;
    let mut extracted_files = Vec::new();
    let mut buf = [0u8; 64 * 1024];

    for (entry, rel) in validated {
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest_dir.join(&rel);
        if entry.is_dir {
            fs::create_dir_all(&target)?;
            continue;
        }

        if entry.local_header_offset + 30 > file_len {
            return Err(EngineError::Metadata(format!(
                "Truncated ZIP local header for {}",
                entry.name
            )));
        }
        file.seek(SeekFrom::Start(entry.local_header_offset))?;
        let mut lh = [0u8; 30];
        file.read_exact(&mut lh)?;
        if read_u32_le(&lh, 0)? != ZIP_SIG_LOCAL_HEADER {
            return Err(EngineError::Metadata(format!(
                "Invalid ZIP local header signature for {}",
                entry.name
            )));
        }
        let lh_name_len = read_u16_le(&lh, 26)? as u64;
        let lh_extra_len = read_u16_le(&lh, 28)? as u64;
        let data_offset = entry
            .local_header_offset
            .saturating_add(30)
            .saturating_add(lh_name_len)
            .saturating_add(lh_extra_len);
        if data_offset.saturating_add(entry.comp_size) > file_len {
            return Err(EngineError::Metadata(format!(
                "Truncated ZIP entry payload for {}",
                entry.name
            )));
        }

        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }

        file.seek(SeekFrom::Start(data_offset))?;
        let mut out_file = BufWriter::new(File::create(&target)?);
        let mut crc_hasher = Crc32Hasher::new();
        let mut written: u64 = 0;

        {
            let limited = (&mut file).take(entry.comp_size);
            match entry.method {
                0 => {
                    let mut reader = limited;
                    loop {
                        let n = reader.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        crc_hasher.update(&buf[..n]);
                        out_file.write_all(&buf[..n])?;
                        written += n as u64;
                    }
                }
                8 => {
                    let mut decoder = DeflateDecoder::new(limited);
                    loop {
                        let n = decoder.read(&mut buf)?;
                        if n == 0 {
                            break;
                        }
                        crc_hasher.update(&buf[..n]);
                        out_file.write_all(&buf[..n])?;
                        written += n as u64;
                    }
                }
                other => {
                    return Err(EngineError::InvalidInput(format!(
                        "Unsupported ZIP compression method {other} for {}",
                        entry.name
                    )));
                }
            }
        }

        out_file.flush()?;
        drop(out_file);

        let actual_crc = crc_hasher.finalize();
        if actual_crc != entry.crc32 {
            let _ = fs::remove_file(&target);
            return Err(EngineError::Metadata(format!(
                "ZIP CRC-32 mismatch for {} (expected {:08x}, got {:08x})",
                entry.name, entry.crc32, actual_crc
            )));
        }
        if written != entry.uncomp_size {
            let _ = fs::remove_file(&target);
            return Err(EngineError::Metadata(format!(
                "ZIP uncompressed size mismatch for {} (expected {}, got {})",
                entry.name, entry.uncomp_size, written
            )));
        }

        extracted_files.push(target);
    }

    Ok(extracted_files)
}

// ---------------------------------------------------------------------------
// Release Pack Manifest, Strict Discovery Precedence & Environment Inspection
// ---------------------------------------------------------------------------

const DEFAULT_GITHUB_RELEASE_REPO: &str = "https://github.com/IDKonly/Comfy-image-browser";

/// All-zero placeholder SHA-256 used only in unconfigured dev fallback manifests.
pub const PLACEHOLDER_SHA256: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// Version-pinned default GitHub Release manifest metadata generated at compile time by
/// `crates/prompt-engine/build.rs`. Release builds embed the generated `ai-composer-manifest.json`
/// via `COMFYVIEW_EMBEDDED_MANIFEST_PATH`; dev builds fall back to a `CARGO_PKG_VERSION`-pinned
/// placeholder manifest that fails fast unless overridden via
/// `ComposerConfig::bootstrap_manifest_path` or `COMFYVIEW_BOOTSTRAP_MANIFEST_PATH`.
pub const DEFAULT_MANIFEST_JSON: &str =
    include_str!(concat!(env!("OUT_DIR"), "/embedded_manifest.json"));

/// Returns `true` when `digest` is empty or the placeholder all-zero SHA-256.
pub fn is_placeholder_sha256(digest: &str) -> bool {
    let trimmed = digest.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case(PLACEHOLDER_SHA256)
}

fn pack_has_placeholder_sha256(pack: &PackDescriptor) -> bool {
    is_placeholder_sha256(&pack.sha256)
        || pack.shards.is_empty()
        || pack.shards.iter().any(|s| is_placeholder_sha256(&s.sha256))
}

fn validate_pack_digests(packs: &[PackDescriptor]) -> Result<(), EngineError> {
    for pack in packs {
        if is_placeholder_sha256(&pack.sha256) {
            return Err(EngineError::InvalidInput(format!(
                "Release manifest pack `{}` has a placeholder all-zero SHA-256 digest. \
                 Provide a generated release manifest (ai-composer-manifest.json via \
                 COMFYVIEW_BOOTSTRAP_MANIFEST_PATH) or use a release binary built with \
                 COMFYVIEW_EMBEDDED_MANIFEST_PATH.",
                pack.id
            )));
        }
        for shard in &pack.shards {
            if is_placeholder_sha256(&shard.sha256) {
                return Err(EngineError::InvalidInput(format!(
                    "Release manifest shard `{}` (pack `{}`) has a placeholder all-zero SHA-256 digest. \
                     Provide a generated release manifest (ai-composer-manifest.json via \
                     COMFYVIEW_BOOTSTRAP_MANIFEST_PATH) or use a release binary built with \
                     COMFYVIEW_EMBEDDED_MANIFEST_PATH.",
                    shard.file_name, pack.id
                )));
            }
        }
    }
    Ok(())
}

static PROBE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Single downloadable shard of a release pack (always `< 2.0 GiB` for GitHub Releases).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackShard {
    pub file_name: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Descriptor for one version-pinned release pack (`base_pack`, `runtime_cpu`, or `runtime_cuda`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackDescriptor {
    pub id: String,
    pub label: String,
    pub total_bytes: u64,
    pub sha256: String,
    pub shards: Vec<PackShard>,
}

/// Version-pinned GitHub Release pack manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasePackManifest {
    pub version: String,
    pub base_pack: PackDescriptor,
    pub runtime_cpu: PackDescriptor,
    pub runtime_cuda: PackDescriptor,
}

impl ReleasePackManifest {
    /// Return the embedded default manifest pinned to `env!("CARGO_PKG_VERSION")`.
    pub fn embedded_default() -> Self {
        let mut m: Self = serde_json::from_str(DEFAULT_MANIFEST_JSON)
            .expect("embedded DEFAULT_MANIFEST_JSON must be valid");
        let pkg_ver = env!("CARGO_PKG_VERSION");
        if m.version != pkg_ver {
            m.version = pkg_ver.to_string();
        }
        m
    }

    pub fn runtime_pack(&self, tier: RuntimeTier) -> &PackDescriptor {
        match tier {
            RuntimeTier::Cuda => &self.runtime_cuda,
            RuntimeTier::Cpu => &self.runtime_cpu,
        }
    }

    pub fn all_packs(&self) -> [&PackDescriptor; 3] {
        [&self.base_pack, &self.runtime_cpu, &self.runtime_cuda]
    }
}

/// Portable Python/PyTorch runtime tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeTier {
    Cuda,
    Cpu,
}

impl RuntimeTier {
    pub fn label(self) -> &'static str {
        match self {
            RuntimeTier::Cuda => "CUDA GPU + CPU Fallback Runtime",
            RuntimeTier::Cpu => "Lightweight CPU-Only Runtime",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            RuntimeTier::Cuda => "CUDA",
            RuntimeTier::Cpu => "CPU",
        }
    }
}

/// Target storage location for on-demand / offline pack installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallTarget {
    AppData,
    BesideExe,
}

impl InstallTarget {
    pub fn label(self) -> &'static str {
        match self {
            InstallTarget::AppData => "%APPDATA% (Default)",
            InstallTarget::BesideExe => "Beside Executable (Portable)",
        }
    }
}

/// Source provenance of the resolved Python interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeProvenance {
    CustomPython,
    EnvOverride,
    PortableBesideExe,
    PortableAppData,
    DevWorkspace,
}

impl RuntimeProvenance {
    pub fn badge_label(self) -> &'static str {
        match self {
            RuntimeProvenance::CustomPython => "Custom Python",
            RuntimeProvenance::EnvOverride => "Custom Python (Env)",
            RuntimeProvenance::PortableBesideExe | RuntimeProvenance::PortableAppData => {
                "Portable Runtime"
            }
            RuntimeProvenance::DevWorkspace => "Dev Workspace Python",
        }
    }
}

/// Resolved Python executable paired with its discovery provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPython {
    pub path: PathBuf,
    pub provenance: RuntimeProvenance,
}

/// Full zero-network, zero-Python-spawn snapshot of local `AI Composer` readiness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposerEnvironmentStatus {
    pub ready: bool,
    pub missing_runtime: bool,
    pub missing_base_pack: bool,
    pub missing_worker_scripts: bool,
    pub python_path: Option<PathBuf>,
    pub runtime_provenance: Option<RuntimeProvenance>,
    pub installed_runtime_tier: Option<RuntimeTier>,
    pub custom_python_error: Option<String>,
    pub tools_dir: Option<PathBuf>,
    pub active_suite_dir: Option<PathBuf>,
    pub nvidia_gpu_detected: bool,
    pub recommended_tier: RuntimeTier,
    pub beside_exe_writable: bool,
    pub default_install_target: InstallTarget,
    pub app_data_pack_root: PathBuf,
    pub beside_exe_pack_root: Option<PathBuf>,
    pub release_base_url: String,
    pub manifest: ReleasePackManifest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_error: Option<String>,
}

impl ComposerEnvironmentStatus {
    /// Packs that must be downloaded for the chosen `tier` given current local state.
    pub fn required_packs(&self, tier: RuntimeTier) -> Vec<&PackDescriptor> {
        let mut packs = Vec::new();
        if self.missing_base_pack {
            packs.push(&self.manifest.base_pack);
        }
        if self.missing_runtime {
            packs.push(self.manifest.runtime_pack(tier));
        }
        packs
    }

    /// Exact total download byte size from the version-pinned manifest for `tier`.
    pub fn required_download_bytes(&self, tier: RuntimeTier) -> u64 {
        self.required_packs(tier)
            .into_iter()
            .map(|p| p.total_bytes)
            .sum()
    }

    /// Human-readable runtime provenance badge text for `Setup & Resident ML`.
    pub fn provenance_badge_text(&self, active_device: Option<&str>) -> String {
        if self.custom_python_error.is_some() {
            return "Invalid Custom Python".to_string();
        }
        let Some(prov) = self.runtime_provenance else {
            return "Runtime Not Installed".to_string();
        };
        let device_tag = active_device
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|dev| {
                if dev.to_ascii_lowercase().starts_with("cuda") {
                    "CUDA"
                } else {
                    "CPU"
                }
            })
            .or_else(|| self.installed_runtime_tier.map(RuntimeTier::short_label));
        match device_tag {
            Some(tag) => format!("{} · {tag}", prov.badge_label()),
            None => prov.badge_label().to_string(),
        }
    }
}

/// Format byte sizes cleanly for UI/CLI display (`50.0 MB`, `1.40 GB`, `420 KB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Resolve GitHub Releases asset base URL (`cfg.release_base_url` -> `COMFYVIEW_RELEASE_BASE_URL` -> default `v<ver>`).
pub fn resolve_release_base_url(cfg: &ComposerConfig) -> String {
    if let Some(url) = cfg
        .release_base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return url.trim_end_matches('/').to_string();
    }
    if let Ok(env_url) = std::env::var("COMFYVIEW_RELEASE_BASE_URL") {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            return trimmed.trim_end_matches('/').to_string();
        }
    }
    format!(
        "{DEFAULT_GITHUB_RELEASE_REPO}/releases/download/v{}",
        env!("CARGO_PKG_VERSION")
    )
}

/// Load the version-pinned release pack manifest from `cfg.bootstrap_manifest_path`,
/// `COMFYVIEW_BOOTSTRAP_MANIFEST_PATH`, or the embedded default manifest.
///
/// Explicit manifest file read/parse errors are ALWAYS returned as `Err(...)` and never
/// silently fall back to the embedded default manifest.
pub fn load_manifest(cfg: &ComposerConfig) -> Result<ReleasePackManifest, EngineError> {
    if let Some(path) = &cfg.bootstrap_manifest_path {
        let raw = fs::read_to_string(path).map_err(|e| {
            EngineError::InvalidInput(format!(
                "Failed to read bootstrap manifest at {}: {e}",
                path.display()
            ))
        })?;
        return serde_json::from_str(&raw).map_err(|e| {
            EngineError::InvalidInput(format!(
                "Failed to parse bootstrap manifest at {}: {e}",
                path.display()
            ))
        });
    }
    if let Some(env_path) =
        std::env::var_os("COMFYVIEW_BOOTSTRAP_MANIFEST_PATH").filter(|p| !p.is_empty())
    {
        let path = PathBuf::from(env_path);
        let raw = fs::read_to_string(&path).map_err(|e| {
            EngineError::InvalidInput(format!(
                "Failed to read COMFYVIEW_BOOTSTRAP_MANIFEST_PATH at {}: {e}",
                path.display()
            ))
        })?;
        return serde_json::from_str(&raw).map_err(|e| {
            EngineError::InvalidInput(format!(
                "Failed to parse COMFYVIEW_BOOTSTRAP_MANIFEST_PATH at {}: {e}",
                path.display()
            ))
        });
    }
    Ok(ReleasePackManifest::embedded_default())
}

fn is_dev_fallback_disabled(cfg: &ComposerConfig) -> bool {
    cfg.disable_dev_fallback || dev_fallback_env_disabled()
}

fn has_valid_suite(dir: &Path) -> bool {
    dir.join("best.pt").is_file() && dir.join("corpus.json").is_file()
}

fn detect_nvidia_gpu(cfg: &ComposerConfig) -> bool {
    if let Some(override_val) = cfg.nvidia_gpu_override {
        return override_val;
    }
    if let Ok(raw) = std::env::var("COMFYVIEW_DETECT_NVIDIA") {
        let low = raw.trim().to_ascii_lowercase();
        if matches!(low.as_str(), "1" | "true" | "yes") {
            return true;
        }
        if matches!(low.as_str(), "0" | "false" | "no") {
            return false;
        }
    }
    #[cfg(windows)]
    {
        let sys_root = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        if sys_root.join("System32").join("nvcuda.dll").is_file() {
            return true;
        }
    }
    if cfg.query_gpu_in_monitor {
        return crate::v3_monitor::query_nvidia_smi().is_some();
    }
    false
}

/// Atomically probe directory writability by creating and immediately removing a unique temp file.
pub fn probe_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(
        ".comfyview_write_probe_{}_{}.tmp",
        std::process::id(),
        seq
    ));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn resolve_existing_tools_dir(cfg: &ComposerConfig, exe_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = &cfg.tools_dir {
        if has_worker_scripts(dir) {
            return Some(dir.clone());
        }
    }
    if let Some(env_dir) = std::env::var_os("COMFYVIEW_TOOLS_DIR").filter(|d| !d.is_empty()) {
        let p = PathBuf::from(env_dir);
        if has_worker_scripts(&p) {
            return Some(p);
        }
    }
    if let Some(dir) = exe_dir {
        for cand in [dir.join("ai-composer").join("tools"), dir.join("tools")] {
            if has_worker_scripts(&cand) {
                return Some(cand);
            }
        }
    }
    let app_tools = cfg.app_data_dir.join("ai-composer").join("tools");
    if has_worker_scripts(&app_tools) {
        return Some(app_tools);
    }
    if !is_dev_fallback_disabled(cfg) {
        let dev_tools = dev_workspace_tools_dir();
        if has_worker_scripts(&dev_tools) {
            return Some(dev_tools);
        }
    }
    None
}

fn resolve_active_suite_dir(
    cfg: &ComposerConfig,
    exe_dir: Option<&Path>,
    tools_dir: Option<&Path>,
) -> Option<PathBuf> {
    let data_dir = cfg
        .data_dir
        .clone()
        .unwrap_or_else(|| v3_store::v3_data_dir(Some(&cfg.app_data_dir)));
    let user_suite = v3_store::suite_dir(&data_dir);
    if has_valid_suite(&user_suite) {
        return Some(user_suite);
    }
    if let Some(explicit) = &cfg.base_suite_dir {
        if has_valid_suite(explicit) {
            return Some(explicit.clone());
        }
    }
    if let Some(env_base) = std::env::var_os("COMFYVIEW_BASE_SUITE_DIR").filter(|p| !p.is_empty()) {
        let p = PathBuf::from(env_base);
        if has_valid_suite(&p) {
            return Some(p);
        }
    }
    if let Some(dir) = exe_dir {
        for cand in [
            dir.join("ai-composer").join("base_suite"),
            dir.join("base_suite"),
        ] {
            if has_valid_suite(&cand) {
                return Some(cand);
            }
        }
    }
    let app_base = cfg.app_data_dir.join("ai-composer").join("base_suite");
    if has_valid_suite(&app_base) {
        return Some(app_base);
    }
    if let Some(tools) = tools_dir {
        let tools_base = tools.join("v3").join("base_suite");
        if has_valid_suite(&tools_base) {
            return Some(tools_base);
        }
    }
    None
}

/// Resolve Python interpreter with strict precedence and provenance:
/// 1. Explicit `cfg.python_override` (validates immediately; NEVER falls back on error)
/// 2. `COMFYVIEW_PYTHON` env override
/// 3. Portable pack beside `exe_dir` (`<exe_dir>/ai-composer/runtime/...` or `<exe_dir>/python/...`)
/// 4. On-demand pack in `%APPDATA%` (`<app_data_dir>/ai-composer/runtime/...`)
/// 5. Dev workspace venvs / `PATH` (ONLY when dev source tree exists AND dev fallback is enabled).
pub fn resolve_python_runtime(
    cfg: &ComposerConfig,
    tools_dir: Option<&Path>,
) -> Result<Option<ResolvedPython>, EngineError> {
    if let Some(chosen) = cfg
        .python_override
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        let path = PathBuf::from(chosen);
        if path.is_dir() {
            return venv_python(&path)
                .map(|py| {
                    Some(ResolvedPython {
                        path: py,
                        provenance: RuntimeProvenance::CustomPython,
                    })
                })
                .ok_or_else(|| {
                    EngineError::InvalidInput(format!("No Python found in environment: {chosen}"))
                });
        }
        if path.is_file() {
            return Ok(Some(ResolvedPython {
                path,
                provenance: RuntimeProvenance::CustomPython,
            }));
        }
        if let Some(resolved) = resolve_command_on_path(chosen) {
            return Ok(Some(ResolvedPython {
                path: resolved,
                provenance: RuntimeProvenance::CustomPython,
            }));
        }
        return Err(EngineError::InvalidInput(format!(
            "Configured Python interpreter does not exist: {chosen}"
        )));
    }

    if let Some(env_py) = std::env::var_os("COMFYVIEW_PYTHON").filter(|p| !p.is_empty()) {
        let path = PathBuf::from(&env_py);
        if path.is_dir() {
            if let Some(py) = venv_python(&path) {
                return Ok(Some(ResolvedPython {
                    path: py,
                    provenance: RuntimeProvenance::EnvOverride,
                }));
            }
        } else if path.is_file() {
            return Ok(Some(ResolvedPython {
                path,
                provenance: RuntimeProvenance::EnvOverride,
            }));
        }
        return Err(EngineError::InvalidInput(format!(
            "COMFYVIEW_PYTHON does not exist: {}",
            path.display()
        )));
    }

    let exe_dir = cfg.exe_dir_override.clone().or_else(current_exe_dir);
    if let Some(dir) = &exe_dir {
        if let Some(py) = portable_runtime_python(&dir.join("ai-composer").join("runtime"))
            .or_else(|| portable_runtime_python(&dir.join("python")))
        {
            return Ok(Some(ResolvedPython {
                path: py,
                provenance: RuntimeProvenance::PortableBesideExe,
            }));
        }
    }

    let app_runtime = cfg.app_data_dir.join("ai-composer").join("runtime");
    if let Some(py) = portable_runtime_python(&app_runtime) {
        return Ok(Some(ResolvedPython {
            path: py,
            provenance: RuntimeProvenance::PortableAppData,
        }));
    }

    if !is_dev_fallback_disabled(cfg) && dev_source_tree_exists() {
        let tools_root = tools_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(dev_workspace_tools_dir);
        let homes = [
            tools_root.join("v3"),
            tools_root.clone(),
            tools_root.join(".."),
            tools_root.join("..").join(".."),
        ];
        for home in homes {
            for env_name in [".venv", "venv", "eg2-venv"] {
                if let Some(py) = venv_python(&home.join(env_name)) {
                    return Ok(Some(ResolvedPython {
                        path: py,
                        provenance: RuntimeProvenance::DevWorkspace,
                    }));
                }
            }
        }
        if let Some(py) =
            resolve_command_on_path("python").or_else(|| resolve_command_on_path("python3"))
        {
            return Ok(Some(ResolvedPython {
                path: py,
                provenance: RuntimeProvenance::DevWorkspace,
            }));
        }
    }

    Ok(None)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InstalledPackManifest {
    version: String,
    #[serde(default)]
    runtime_tier: Option<RuntimeTier>,
    #[serde(default)]
    installed_packs: Vec<String>,
    #[serde(default)]
    installed_at_unix: u64,
}

fn read_installed_runtime_tier(pack_root: &Path) -> Option<RuntimeTier> {
    let raw = fs::read_to_string(pack_root.join("manifest.json")).ok()?;
    let meta: InstalledPackManifest = serde_json::from_str(&raw).ok()?;
    meta.runtime_tier
}

/// Inspect local `AI Composer` environment readiness with ZERO network calls and ZERO Python spawns.
pub fn inspect_environment(cfg: &ComposerConfig) -> ComposerEnvironmentStatus {
    let exe_dir = cfg.exe_dir_override.clone().or_else(current_exe_dir);
    let app_data_pack_root = cfg.app_data_dir.join("ai-composer");
    let beside_exe_pack_root = exe_dir.as_ref().map(|d| d.join("ai-composer"));
    let beside_exe_writable = exe_dir.as_deref().is_some_and(probe_dir_writable);

    let tools_dir = resolve_existing_tools_dir(cfg, exe_dir.as_deref());
    let active_suite_dir = resolve_active_suite_dir(cfg, exe_dir.as_deref(), tools_dir.as_deref());

    let (python_path, runtime_provenance, custom_python_error) =
        match resolve_python_runtime(cfg, tools_dir.as_deref()) {
            Ok(Some(res)) => (Some(res.path), Some(res.provenance), None),
            Ok(None) => (None, None, None),
            Err(err) => (None, None, Some(err.to_string())),
        };

    let installed_runtime_tier = match runtime_provenance {
        Some(RuntimeProvenance::PortableBesideExe) => beside_exe_pack_root
            .as_deref()
            .and_then(read_installed_runtime_tier),
        Some(RuntimeProvenance::PortableAppData) => {
            read_installed_runtime_tier(&app_data_pack_root)
        }
        _ => None,
    };

    let missing_runtime = python_path.is_none() && custom_python_error.is_none();
    let missing_worker_scripts = tools_dir.is_none();
    let missing_base_pack = active_suite_dir.is_none() || missing_worker_scripts;
    let ready = !missing_runtime && !missing_base_pack && custom_python_error.is_none();

    let nvidia_gpu_detected = detect_nvidia_gpu(cfg);
    let recommended_tier = if nvidia_gpu_detected {
        RuntimeTier::Cuda
    } else {
        RuntimeTier::Cpu
    };

    let release_base_url = resolve_release_base_url(cfg);
    let (manifest, manifest_error) = match load_manifest(cfg) {
        Ok(m) => (m, None),
        Err(err) => {
            log::warn!("[bootstrap] Failed to load explicit release manifest: {err}");
            (
                ReleasePackManifest::embedded_default(),
                Some(err.to_string()),
            )
        }
    };

    ComposerEnvironmentStatus {
        ready,
        missing_runtime,
        missing_base_pack,
        missing_worker_scripts,
        python_path,
        runtime_provenance,
        installed_runtime_tier,
        custom_python_error,
        tools_dir,
        active_suite_dir,
        nvidia_gpu_detected,
        recommended_tier,
        beside_exe_writable,
        default_install_target: InstallTarget::AppData,
        app_data_pack_root,
        beside_exe_pack_root,
        release_base_url,
        manifest,
        manifest_error,
    }
}

// ---------------------------------------------------------------------------
// Async Bootstrap Installer & Offline Pack Importer
// ---------------------------------------------------------------------------

/// Result returned by [`BootstrapInstaller::install_from_release`] and
/// [`BootstrapInstaller::import_offline_packs`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapInstallResult {
    pub target_root: PathBuf,
    pub installed_packs: Vec<String>,
    pub runtime_tier: Option<RuntimeTier>,
    pub health_checked: bool,
    pub worker_pid: Option<u64>,
    pub already_ready: bool,
}

/// RAII staging directory guard guaranteeing zero `.part` or partial files survive
/// errors, cancellations, or panics.
struct StagingGuard {
    dir: PathBuf,
}

impl StagingGuard {
    fn create(target_root: &Path) -> Result<Self, EngineError> {
        fs::create_dir_all(target_root)?;
        let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = target_root.join(format!(".staging_{}_{}", std::process::id(), seq));
        fs::create_dir_all(dir.join("downloads"))?;
        fs::create_dir_all(dir.join("extracted"))?;
        Ok(Self { dir })
    }

    fn downloads_dir(&self) -> PathBuf {
        self.dir.join("downloads")
    }

    fn extracted_dir(&self) -> PathBuf {
        self.dir.join("extracted")
    }

    fn backup_dir(&self) -> PathBuf {
        self.dir.join("backup")
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.dir.exists() {
            for attempt in 0..5 {
                if fs::remove_dir_all(&self.dir).is_ok() || !self.dir.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(30 * (attempt + 1)));
            }
        }
    }
}

fn rename_with_retry(src: &Path, dst: &Path) -> Result<(), EngineError> {
    let mut last_err = None;
    for attempt in 0..12 {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(err) => {
                last_err = Some(err);
                std::thread::sleep(Duration::from_millis(25 * (attempt + 1)));
            }
        }
    }
    Err(EngineError::Io(
        last_err.unwrap_or_else(|| std::io::Error::other("rename failed")),
    ))
}

fn resolve_target_root(
    env: &ComposerEnvironmentStatus,
    target: InstallTarget,
) -> Result<PathBuf, EngineError> {
    match target {
        InstallTarget::AppData => Ok(env.app_data_pack_root.clone()),
        InstallTarget::BesideExe => {
            if !env.beside_exe_writable {
                return Err(EngineError::InvalidInput(
                    "Executable directory is read-only; install into %APPDATA% instead.".into(),
                ));
            }
            env.beside_exe_pack_root.clone().ok_or_else(|| {
                EngineError::InvalidInput("Unable to resolve executable directory.".into())
            })
        }
    }
}

fn emit_progress(progress: Option<&dyn ProgressSink>, pct: f64, stage: &str) {
    if let Some(sink) = progress {
        sink.emit_progress("ai_bootstrap", pct.clamp(0.0, 100.0), stage);
    }
}

/// Pure-Rust on-demand GitHub Releases bootstrapper and offline `.zip` pack importer.
pub struct BootstrapInstaller {
    config: ComposerConfig,
    http_client: reqwest::Client,
}

impl BootstrapInstaller {
    pub fn new(config: ComposerConfig, http_client: reqwest::Client) -> Self {
        Self {
            config,
            http_client,
        }
    }

    /// Construct with a streaming-safe `reqwest::Client` (connect timeout only; no 30s body cap).
    pub fn with_default_http(config: ComposerConfig) -> Self {
        let http_client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .user_agent(format!("ComfyView/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self::new(config, http_client)
    }

    /// Download required packs from GitHub Releases (or configured `release_base_url`), verify
    /// per-shard and combined SHA-256 checksums, extract into staging, run an isolated `ml_worker`
    /// `ping` health check, and atomically swap into `<target_root>`.
    pub async fn install_from_release(
        &self,
        tier: RuntimeTier,
        target: InstallTarget,
        progress: Option<&dyn ProgressSink>,
        cancel: CancellationToken,
    ) -> Result<BootstrapInstallResult, EngineError> {
        if cancel.is_cancelled() {
            return Err(EngineError::InvalidInput("Bootstrap cancelled".into()));
        }

        let manifest = load_manifest(&self.config)?;
        let mut env = inspect_environment(&self.config);
        env.manifest = manifest;
        env.manifest_error = None;
        if let Some(err) = env.custom_python_error {
            return Err(EngineError::InvalidInput(err));
        }
        if env.ready {
            let root = match env.runtime_provenance {
                Some(RuntimeProvenance::PortableBesideExe) => env
                    .beside_exe_pack_root
                    .clone()
                    .unwrap_or_else(|| env.app_data_pack_root.clone()),
                _ => env.app_data_pack_root.clone(),
            };
            emit_progress(progress, 100.0, "AI Composer is already installed");
            return Ok(BootstrapInstallResult {
                target_root: root,
                installed_packs: Vec::new(),
                runtime_tier: env.installed_runtime_tier,
                health_checked: false,
                worker_pid: None,
                already_ready: true,
            });
        }

        let target_root = resolve_target_root(&env, target)?;
        let required_packs: Vec<PackDescriptor> =
            env.required_packs(tier).into_iter().cloned().collect();
        if required_packs.is_empty() {
            return Ok(BootstrapInstallResult {
                target_root,
                installed_packs: Vec::new(),
                runtime_tier: env.installed_runtime_tier,
                health_checked: false,
                worker_pid: None,
                already_ready: true,
            });
        }

        validate_pack_digests(&required_packs)?;

        let staging = StagingGuard::create(&target_root)?;
        let total_download_bytes: u64 = required_packs
            .iter()
            .flat_map(|p| p.shards.iter())
            .map(|s| s.size_bytes)
            .sum::<u64>()
            .max(1);
        let mut downloaded_so_far: u64 = 0;
        let started_at = Instant::now();
        let mut installed_ids = Vec::new();
        let mut installed_tier = env.installed_runtime_tier;

        for pack in &required_packs {
            if pack.shards.is_empty() {
                return Err(EngineError::InvalidInput(format!(
                    "Release manifest pack `{}` has zero shards",
                    pack.id
                )));
            }

            let mut shard_part_paths = Vec::with_capacity(pack.shards.len());
            for (shard_ix, shard) in pack.shards.iter().enumerate() {
                if cancel.is_cancelled() {
                    return Err(EngineError::InvalidInput("Bootstrap cancelled".into()));
                }
                let url = format!("{}/{}", env.release_base_url, shard.file_name);
                let part_path = staging
                    .downloads_dir()
                    .join(format!("{}.part", shard.file_name));

                let mut resp = tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err(EngineError::InvalidInput("Bootstrap cancelled".into()));
                    }
                    r = self.http_client.get(&url).send() => {
                        r.map_err(|e| EngineError::Http(format!("Failed to request {url}: {e}")))?
                    }
                };
                if !resp.status().is_success() {
                    return Err(EngineError::Http(format!(
                        "Download failed for {} (HTTP {})",
                        shard.file_name,
                        resp.status().as_u16()
                    )));
                }

                let mut out = tokio::fs::File::create(&part_path).await?;
                let mut shard_hasher = Sha256Hasher::new();
                let mut shard_bytes: u64 = 0;
                let mut last_emit = Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(Instant::now);

                loop {
                    let next_chunk = tokio::select! {
                        _ = cancel.cancelled() => {
                            drop(out);
                            let _ = fs::remove_file(&part_path);
                            return Err(EngineError::InvalidInput("Bootstrap cancelled".into()));
                        }
                        chunk = resp.chunk() => {
                            chunk.map_err(|e| EngineError::Http(format!("Stream error for {}: {e}", shard.file_name)))?
                        }
                    };
                    let Some(bytes) = next_chunk else {
                        break;
                    };
                    out.write_all(&bytes).await?;
                    shard_hasher.update(&bytes);
                    shard_bytes += bytes.len() as u64;
                    downloaded_so_far += bytes.len() as u64;

                    if last_emit.elapsed() >= Duration::from_millis(60) {
                        let elapsed = started_at.elapsed().as_secs_f64().max(0.001);
                        let mbps = (downloaded_so_far as f64 / (1024.0 * 1024.0)) / elapsed;
                        let pct = ((downloaded_so_far as f64 / total_download_bytes as f64) * 78.0)
                            .min(78.0);
                        let shard_suffix = if pack.shards.len() > 1 {
                            format!(" (part {}/{})", shard_ix + 1, pack.shards.len())
                        } else {
                            String::new()
                        };
                        emit_progress(
                            progress,
                            pct,
                            &format!(
                                "Downloading {}{shard_suffix} — {} / {} ({mbps:.1} MB/s)",
                                pack.label,
                                format_bytes(downloaded_so_far),
                                format_bytes(total_download_bytes)
                            ),
                        );
                        last_emit = Instant::now();
                    }
                }
                out.flush().await?;
                drop(out);

                if shard.size_bytes > 0 && shard_bytes != shard.size_bytes {
                    let _ = fs::remove_file(&part_path);
                    return Err(EngineError::Metadata(format!(
                        "Truncated or unexpected size for {} (expected {} bytes, got {} bytes)",
                        shard.file_name, shard.size_bytes, shard_bytes
                    )));
                }
                let actual_shard_hash = shard_hasher.finalize_hex();
                if !actual_shard_hash.eq_ignore_ascii_case(&shard.sha256) {
                    let _ = fs::remove_file(&part_path);
                    return Err(EngineError::Metadata(format!(
                        "SHA-256 checksum mismatch for {} (expected {}, got {}). Partial file deleted.",
                        shard.file_name, shard.sha256, actual_shard_hash
                    )));
                }
                shard_part_paths.push(part_path);
            }

            // Reassemble shard(s) sequentially into combined `.zip` and verify combined SHA-256.
            emit_progress(
                progress,
                80.0,
                &format!("Verifying & assembling {}…", pack.label),
            );
            let combined_zip = staging.downloads_dir().join(format!("{}.zip", pack.id));
            let pack_sha = pack.sha256.clone();
            let pack_label = pack.label.clone();
            let cancel_c = cancel.clone();
            let combined_zip_c = combined_zip.clone();
            tokio::task::spawn_blocking(move || {
                reassemble_and_verify_shards(
                    &shard_part_paths,
                    &combined_zip_c,
                    &pack_sha,
                    &pack_label,
                    &cancel_c,
                    true,
                )
            })
            .await
            .map_err(|e| EngineError::Metadata(format!("Assembly task failed: {e}")))??;

            // Extract verified `.zip` into staging.
            emit_progress(progress, 85.0, &format!("Extracting {}…", pack.label));
            let extracted_dir = staging.extracted_dir();
            let zip_for_extract = combined_zip.clone();
            tokio::task::spawn_blocking(move || {
                extract_zip_to_dir(&zip_for_extract, &extracted_dir)
            })
            .await
            .map_err(|e| EngineError::Metadata(format!("Extract task failed: {e}")))??;
            let _ = fs::remove_file(&combined_zip);

            installed_ids.push(pack.id.clone());
            if pack.id == env.manifest.runtime_cuda.id {
                installed_tier = Some(RuntimeTier::Cuda);
            } else if pack.id == env.manifest.runtime_cpu.id {
                installed_tier = Some(RuntimeTier::Cpu);
            }
        }

        self.verify_and_swap(
            &env,
            &staging,
            &target_root,
            installed_ids,
            installed_tier,
            progress,
            &cancel,
        )
        .await
    }

    /// Import one or more locally transferred offline `.zip` pack archives (or multi-part shards),
    /// verify SHA-256 cryptographic digests against the version-pinned manifest, extract into
    /// staging, run an isolated `ml_worker` `ping` health check, and atomically swap into place.
    pub async fn import_offline_packs(
        &self,
        zip_paths: &[PathBuf],
        target: InstallTarget,
        progress: Option<&dyn ProgressSink>,
        cancel: CancellationToken,
    ) -> Result<BootstrapInstallResult, EngineError> {
        if cancel.is_cancelled() {
            return Err(EngineError::InvalidInput("Offline import cancelled".into()));
        }
        if zip_paths.is_empty() {
            return Err(EngineError::InvalidInput(
                "Select at least one AI Composer pack (.zip) file to import.".into(),
            ));
        }

        let manifest = load_manifest(&self.config)?;
        if manifest
            .all_packs()
            .into_iter()
            .all(pack_has_placeholder_sha256)
        {
            return Err(EngineError::InvalidInput(
                "Release manifest contains only placeholder all-zero SHA-256 digests. \
                 Provide a generated release manifest (ai-composer-manifest.json via \
                 COMFYVIEW_BOOTSTRAP_MANIFEST_PATH) or use a release binary built with \
                 COMFYVIEW_EMBEDDED_MANIFEST_PATH."
                    .into(),
            ));
        }

        let mut env = inspect_environment(&self.config);
        env.manifest = manifest;
        env.manifest_error = None;
        let target_root = resolve_target_root(&env, target)?;
        let staging = StagingGuard::create(&target_root)?;

        emit_progress(progress, 15.0, "Verifying offline pack SHA-256 digests…");

        // Hash each selected input file on a blocking thread and match against manifest packs/shards.
        let paths_owned = zip_paths.to_vec();
        let cancel_hash = cancel.clone();
        let hashed_inputs: Vec<(PathBuf, String, u64)> = tokio::task::spawn_blocking(move || {
            let mut out = Vec::with_capacity(paths_owned.len());
            for path in paths_owned {
                if cancel_hash.is_cancelled() {
                    return Err(EngineError::InvalidInput("Offline import cancelled".into()));
                }
                if !path.is_file() {
                    return Err(EngineError::InvalidInput(format!(
                        "Offline pack file not found: {}",
                        path.display()
                    )));
                }
                let size = fs::metadata(&path)?.len();
                let digest = sha256_file(&path)?;
                out.push((path, digest, size));
            }
            Ok::<_, EngineError>(out)
        })
        .await
        .map_err(|e| EngineError::Metadata(format!("Hash task failed: {e}")))??;

        let manifest = &env.manifest;
        let mut matched_full: HashMap<String, (&PackDescriptor, PathBuf)> = HashMap::new();
        let mut matched_shards: HashMap<String, HashMap<usize, PathBuf>> = HashMap::new();

        for (path, digest, size) in &hashed_inputs {
            let mut matched = false;
            for pack in manifest.all_packs() {
                if !is_placeholder_sha256(&pack.sha256)
                    && digest.eq_ignore_ascii_case(&pack.sha256)
                    && (pack.total_bytes == 0 || *size == pack.total_bytes)
                {
                    matched_full.insert(pack.id.clone(), (pack, path.clone()));
                    matched = true;
                    break;
                }
                for (ix, shard) in pack.shards.iter().enumerate() {
                    if !is_placeholder_sha256(&shard.sha256)
                        && digest.eq_ignore_ascii_case(&shard.sha256)
                        && (shard.size_bytes == 0 || *size == shard.size_bytes)
                    {
                        matched_shards
                            .entry(pack.id.clone())
                            .or_default()
                            .insert(ix, path.clone());
                        matched = true;
                        break;
                    }
                }
                if matched {
                    break;
                }
            }
            if !matched {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                return Err(EngineError::Metadata(format!(
                    "SHA-256 verification failed for offline pack `{name}` (digest {digest} does not match manifest v{}). Archive may be tampered, truncated, or for a different version.",
                    manifest.version
                )));
            }
        }

        // Resolve full packs and fully-supplied multi-part shard packs.
        let mut archives_to_extract: Vec<(PackDescriptor, PathBuf)> = Vec::new();
        for pack in manifest.all_packs() {
            if let Some((_, src_path)) = matched_full.get(&pack.id) {
                let staged_zip = staging.downloads_dir().join(format!("{}.zip", pack.id));
                fs::copy(src_path, &staged_zip)?;
                archives_to_extract.push((pack.clone(), staged_zip));
            } else if let Some(shard_map) = matched_shards.get(&pack.id) {
                if shard_map.len() != pack.shards.len() {
                    return Err(EngineError::InvalidInput(format!(
                        "Incomplete multi-part offline pack `{}`: supplied {} of {} shard(s).",
                        pack.label,
                        shard_map.len(),
                        pack.shards.len()
                    )));
                }
                let mut ordered = Vec::with_capacity(pack.shards.len());
                for ix in 0..pack.shards.len() {
                    let Some(p) = shard_map.get(&ix) else {
                        return Err(EngineError::InvalidInput(format!(
                            "Missing shard {} for `{}`",
                            ix + 1,
                            pack.label
                        )));
                    };
                    ordered.push(p.clone());
                }
                let combined_zip = staging.downloads_dir().join(format!("{}.zip", pack.id));
                let pack_sha = pack.sha256.clone();
                let pack_label = pack.label.clone();
                let cancel_c = cancel.clone();
                let combined_zip_c = combined_zip.clone();
                tokio::task::spawn_blocking(move || {
                    reassemble_and_verify_shards(
                        &ordered,
                        &combined_zip_c,
                        &pack_sha,
                        &pack_label,
                        &cancel_c,
                        false,
                    )
                })
                .await
                .map_err(|e| EngineError::Metadata(format!("Assembly task failed: {e}")))??;
                archives_to_extract.push((pack.clone(), combined_zip));
            }
        }

        let mut installed_ids = Vec::new();
        let mut installed_tier = env.installed_runtime_tier;
        let total = archives_to_extract.len().max(1);

        for (ix, (pack, zip_path)) in archives_to_extract.into_iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(EngineError::InvalidInput("Offline import cancelled".into()));
            }
            let pct = 35.0 + ((ix as f64 / total as f64) * 50.0);
            emit_progress(progress, pct, &format!("Extracting {}…", pack.label));
            let extracted_dir = staging.extracted_dir();
            let zip_for_extract = zip_path.clone();
            tokio::task::spawn_blocking(move || {
                extract_zip_to_dir(&zip_for_extract, &extracted_dir)
            })
            .await
            .map_err(|e| EngineError::Metadata(format!("Extract task failed: {e}")))??;
            let _ = fs::remove_file(&zip_path);

            installed_ids.push(pack.id.clone());
            if pack.id == manifest.runtime_cuda.id {
                installed_tier = Some(RuntimeTier::Cuda);
            } else if pack.id == manifest.runtime_cpu.id {
                installed_tier = Some(RuntimeTier::Cpu);
            }
        }

        self.verify_and_swap(
            &env,
            &staging,
            &target_root,
            installed_ids,
            installed_tier,
            progress,
            &cancel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn verify_and_swap(
        &self,
        env: &ComposerEnvironmentStatus,
        staging: &StagingGuard,
        target_root: &Path,
        installed_packs: Vec<String>,
        runtime_tier: Option<RuntimeTier>,
        progress: Option<&dyn ProgressSink>,
        cancel: &CancellationToken,
    ) -> Result<BootstrapInstallResult, EngineError> {
        if cancel.is_cancelled() {
            return Err(EngineError::InvalidInput("Bootstrap cancelled".into()));
        }

        let extracted = staging.extracted_dir();
        let staged_python = portable_runtime_python(&extracted.join("runtime"));
        let check_python = staged_python.clone().or_else(|| env.python_path.clone());

        let staged_tools = extracted.join("tools");
        let check_tools = if has_worker_scripts(&staged_tools) {
            Some(staged_tools)
        } else {
            env.tools_dir.clone()
        };

        let mut health_checked = false;
        let mut worker_pid = None;

        if let (Some(py), Some(tools)) = (check_python, check_tools) {
            let worker_script = tools.join("v3").join("ml_worker.py");
            if worker_script.is_file() {
                emit_progress(progress, 92.0, "Running ML worker health check…");
                let probe_client = MlWorkerClient::new(MlWorkerConfig {
                    python: Some(py.to_string_lossy().into_owned()),
                    tools_dir: Some(tools.clone()),
                    app_data_dir: Some(self.config.app_data_dir.clone()),
                    data_dir: self.config.data_dir.clone(),
                    exe_dir_override: self.config.exe_dir_override.clone(),
                    base_suite_dir: self.config.base_suite_dir.clone(),
                    bundled_danbooru_csv: self.config.bundled_danbooru_csv.clone(),
                    idle_unload: None,
                    request_timeout: Duration::from_secs(30),
                    custom_args: Some(vec![
                        "-B".to_string(),
                        "-X".to_string(),
                        "utf8".to_string(),
                        "-u".to_string(),
                        "-W".to_string(),
                        "ignore".to_string(),
                        worker_script.to_string_lossy().into_owned(),
                        "--idle-unload-secs".to_string(),
                        "0".to_string(),
                    ]),
                });

                let ping_res = tokio::select! {
                    _ = cancel.cancelled() => {
                        let _ = probe_client.cancel_active().await;
                        return Err(EngineError::InvalidInput("Bootstrap cancelled".into()));
                    }
                    res = probe_client.ping() => res
                };

                let _ = probe_client.shutdown().await;
                drop(probe_client);

                let val = ping_res.map_err(|e| {
                    EngineError::Metadata(format!(
                        "Staged AI Composer runtime failed ml_worker health check: {e}"
                    ))
                })?;
                if val.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                    return Err(EngineError::Metadata(format!(
                        "Staged AI Composer runtime reported unhealthy ping: {val}"
                    )));
                }
                worker_pid = val.get("pid").and_then(|v| v.as_u64());
                health_checked = true;
            }
        }

        emit_progress(progress, 96.0, "Activating installed packs…");

        // Merge with any previously installed pack records in `<target_root>/manifest.json`.
        let mut merged_packs = fs::read_to_string(target_root.join("manifest.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<InstalledPackManifest>(&raw).ok())
            .map(|m| m.installed_packs)
            .unwrap_or_default();
        for id in &installed_packs {
            if !merged_packs.contains(id) {
                merged_packs.push(id.clone());
            }
        }

        let installed_meta = InstalledPackManifest {
            version: env.manifest.version.clone(),
            runtime_tier,
            installed_packs: merged_packs,
            installed_at_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        };
        let staged_manifest = extracted.join("manifest.json");
        fs::write(
            &staged_manifest,
            serde_json::to_string_pretty(&installed_meta)?,
        )?;

        // Atomically swap managed subdirectories (`runtime`, `tools`, `experiments`, `base_suite`, `tags`).
        let backup_root = staging.backup_dir();
        fs::create_dir_all(&backup_root)?;
        let managed_dirs = ["runtime", "tools", "experiments", "base_suite", "tags"];
        let mut swapped: Vec<(&str, bool)> = Vec::new();

        for name in managed_dirs {
            let src = extracted.join(name);
            if !src.exists() {
                continue;
            }
            let dst = target_root.join(name);
            let bak = backup_root.join(name);
            let had_prev = dst.exists();
            if had_prev {
                if let Err(err) = rename_with_retry(&dst, &bak) {
                    rollback_swapped_dirs(target_root, &backup_root, &swapped);
                    return Err(err);
                }
            }
            if let Err(err) = rename_with_retry(&src, &dst) {
                if had_prev {
                    let _ = rename_with_retry(&bak, &dst);
                }
                rollback_swapped_dirs(target_root, &backup_root, &swapped);
                return Err(err);
            }
            swapped.push((name, had_prev));
        }

        // Swap `manifest.json` last so incomplete packs never look finalized.
        let dst_manifest = target_root.join("manifest.json");
        if dst_manifest.exists() {
            let _ = fs::remove_file(&dst_manifest);
        }
        rename_with_retry(&staged_manifest, &dst_manifest)?;

        emit_progress(progress, 100.0, "AI Composer setup complete");
        Ok(BootstrapInstallResult {
            target_root: target_root.to_path_buf(),
            installed_packs,
            runtime_tier,
            health_checked,
            worker_pid,
            already_ready: false,
        })
    }
}

fn rollback_swapped_dirs(target_root: &Path, backup_root: &Path, swapped: &[(&str, bool)]) {
    for (name, had_prev) in swapped.iter().rev() {
        let dst = target_root.join(name);
        let _ = fs::remove_dir_all(&dst);
        if *had_prev {
            let bak = backup_root.join(name);
            if bak.exists() {
                let _ = rename_with_retry(&bak, &dst);
            }
        }
    }
}

fn reassemble_and_verify_shards(
    shard_paths: &[PathBuf],
    combined_zip: &Path,
    expected_sha256: &str,
    label: &str,
    cancel: &CancellationToken,
    delete_shards: bool,
) -> Result<(), EngineError> {
    let mut out = BufWriter::new(File::create(combined_zip)?);
    let mut combined_hasher = Sha256Hasher::new();
    let mut buf = [0u8; 64 * 1024];

    for shard_path in shard_paths {
        let mut reader = BufReader::new(File::open(shard_path)?);
        loop {
            if cancel.is_cancelled() {
                drop(out);
                let _ = fs::remove_file(combined_zip);
                return Err(EngineError::InvalidInput("Bootstrap cancelled".into()));
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            combined_hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
    }
    out.flush()?;
    drop(out);

    let actual_combined = combined_hasher.finalize_hex();
    if !actual_combined.eq_ignore_ascii_case(expected_sha256) {
        let _ = fs::remove_file(combined_zip);
        return Err(EngineError::Metadata(format!(
            "Combined SHA-256 mismatch for {label} (expected {expected_sha256}, got {actual_combined})"
        )));
    }
    if delete_shards {
        for shard_path in shard_paths {
            let _ = fs::remove_file(shard_path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::DeflateEncoder;
    use flate2::Compression;

    fn build_test_zip(entries: &[(&str, &[u8], u16)], force_zip64: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();

        for (name, data, method) in entries {
            let local_offset = out.len() as u64;
            let raw_crc = test_ieee_crc32(data);
            let compressed = match *method {
                0 => data.to_vec(),
                8 => {
                    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
                    enc.write_all(data).unwrap();
                    enc.finish().unwrap()
                }
                other => panic!("unsupported test method {other}"),
            };
            let name_bytes = name.as_bytes();
            let comp_len = compressed.len() as u64;
            let uncomp_len = data.len() as u64;

            let (lh_comp, lh_uncomp, lh_extra) = if force_zip64 {
                let mut ex = Vec::new();
                ex.extend_from_slice(&0x0001u16.to_le_bytes());
                ex.extend_from_slice(&16u16.to_le_bytes());
                ex.extend_from_slice(&uncomp_len.to_le_bytes());
                ex.extend_from_slice(&comp_len.to_le_bytes());
                (0xFFFF_FFFFu32, 0xFFFF_FFFFu32, ex)
            } else {
                (comp_len as u32, uncomp_len as u32, Vec::new())
            };

            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&(if force_zip64 { 45u16 } else { 20u16 }).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&raw_crc.to_le_bytes());
            out.extend_from_slice(&lh_comp.to_le_bytes());
            out.extend_from_slice(&lh_uncomp.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&(lh_extra.len() as u16).to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&lh_extra);
            out.extend_from_slice(&compressed);

            let (cd_comp, cd_uncomp, cd_off, cd_extra) = if force_zip64 {
                let mut ex = Vec::new();
                ex.extend_from_slice(&0x0001u16.to_le_bytes());
                ex.extend_from_slice(&24u16.to_le_bytes());
                ex.extend_from_slice(&uncomp_len.to_le_bytes());
                ex.extend_from_slice(&comp_len.to_le_bytes());
                ex.extend_from_slice(&local_offset.to_le_bytes());
                (0xFFFF_FFFFu32, 0xFFFF_FFFFu32, 0xFFFF_FFFFu32, ex)
            } else {
                (
                    comp_len as u32,
                    uncomp_len as u32,
                    local_offset as u32,
                    Vec::new(),
                )
            };

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&(if force_zip64 { 45u16 } else { 20u16 }).to_le_bytes());
            central.extend_from_slice(&(if force_zip64 { 45u16 } else { 20u16 }).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&raw_crc.to_le_bytes());
            central.extend_from_slice(&cd_comp.to_le_bytes());
            central.extend_from_slice(&cd_uncomp.to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&(cd_extra.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u32.to_le_bytes());
            central.extend_from_slice(&cd_off.to_le_bytes());
            central.extend_from_slice(name_bytes);
            central.extend_from_slice(&cd_extra);
        }

        let cd_offset = out.len() as u64;
        let cd_size = central.len() as u64;
        let count = entries.len() as u64;
        out.extend_from_slice(&central);

        if force_zip64 {
            let z64_eocd_offset = out.len() as u64;
            out.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
            out.extend_from_slice(&44u64.to_le_bytes());
            out.extend_from_slice(&45u16.to_le_bytes());
            out.extend_from_slice(&45u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(&cd_size.to_le_bytes());
            out.extend_from_slice(&cd_offset.to_le_bytes());

            // ZIP64 EOCD locator
            out.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&z64_eocd_offset.to_le_bytes());
            out.extend_from_slice(&1u32.to_le_bytes());

            // Standard EOCD with sentinel fields
            out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0xFFFFu16.to_le_bytes());
            out.extend_from_slice(&0xFFFFu16.to_le_bytes());
            out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
        } else {
            out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&(count as u16).to_le_bytes());
            out.extend_from_slice(&(count as u16).to_le_bytes());
            out.extend_from_slice(&(cd_size as u32).to_le_bytes());
            out.extend_from_slice(&(cd_offset as u32).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
        }

        out
    }

    // Independent bitwise CRC-32 oracle for test ZIP construction (no shared code with production table).
    fn test_ieee_crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= b as u32;
            for _ in 0..8 {
                if crc & 1 != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }

    #[test]
    fn sha256_matches_nist_fips_180_4_vectors_and_streaming() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );

        let mut h = Sha256Hasher::new();
        let chunk = [b'a'; 1000];
        for _ in 0..1000 {
            h.update(&chunk);
        }
        assert_eq!(
            h.finalize_hex(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );

        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("sample.bin");
        std::fs::write(&f, b"abc").unwrap();
        assert_eq!(
            sha256_file(&f).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn crc32_matches_ieee_802_3_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        let mut h = Crc32Hasher::new();
        h.update(b"1234");
        h.update(b"56789");
        assert_eq!(h.finalize(), 0xCBF4_3926);
    }

    #[test]
    fn pkzip_extracts_store_deflate_and_zip64_and_rejects_traversal_and_bad_crc() {
        let dir = tempfile::tempdir().unwrap();
        let payload = b"1girl, solo, silver hair, blue eyes, masterpiece\n".repeat(40);

        // Standard Store + Deflate
        let zip_std = dir.path().join("std.zip");
        std::fs::write(
            &zip_std,
            build_test_zip(
                &[
                    ("base_suite/active_meta.json", br#"{"mode":"base"}"#, 0),
                    ("tags/danbooru.csv", &payload, 8),
                ],
                false,
            ),
        )
        .unwrap();
        let dest_std = dir.path().join("out_std");
        let extracted = extract_zip_to_dir(&zip_std, &dest_std).unwrap();
        assert_eq!(extracted.len(), 2);
        assert_eq!(
            std::fs::read(dest_std.join("base_suite/active_meta.json")).unwrap(),
            br#"{"mode":"base"}"#
        );
        assert_eq!(
            std::fs::read(dest_std.join("tags/danbooru.csv")).unwrap(),
            payload
        );

        // ZIP64 EOCD + extra fields
        let zip_64 = dir.path().join("z64.zip");
        std::fs::write(
            &zip_64,
            build_test_zip(
                &[("runtime/python312._pth", b"python312.zip\n.\n", 8)],
                true,
            ),
        )
        .unwrap();
        let dest_64 = dir.path().join("out_64");
        extract_zip_to_dir(&zip_64, &dest_64).unwrap();
        assert_eq!(
            std::fs::read(dest_64.join("runtime/python312._pth")).unwrap(),
            b"python312.zip\n.\n"
        );

        // Path traversal rejection
        for bad in [
            "../escape.txt",
            "a/../../escape.txt",
            "/etc/passwd",
            "C:/Windows/evil.dll",
            r"\\server\share\evil.dll",
        ] {
            let bad_zip = dir.path().join("bad.zip");
            std::fs::write(&bad_zip, build_test_zip(&[(bad, b"evil", 0)], false)).unwrap();
            let dest_bad = dir.path().join("out_bad");
            let err = extract_zip_to_dir(&bad_zip, &dest_bad)
                .expect_err(&format!("path {bad} must be rejected"));
            assert!(
                err.to_string().to_lowercase().contains("unsafe")
                    || err.to_string().to_lowercase().contains("traversal")
                    || err.to_string().to_lowercase().contains("invalid"),
                "unexpected error for {bad}: {err}"
            );
        }

        // Corrupted CRC rejection
        let mut corrupt_bytes = build_test_zip(&[("ok.txt", b"hello world", 0)], false);
        let pos = corrupt_bytes
            .windows(11)
            .position(|w| w == b"hello world")
            .unwrap();
        corrupt_bytes[pos] ^= 0xFF;
        let corrupt_zip = dir.path().join("corrupt.zip");
        std::fs::write(&corrupt_zip, &corrupt_bytes).unwrap();
        let dest_corrupt = dir.path().join("out_corrupt");
        let err = extract_zip_to_dir(&corrupt_zip, &dest_corrupt)
            .expect_err("corrupted CRC must be rejected");
        assert!(err.to_string().to_lowercase().contains("crc"));
    }

    fn test_host_python() -> String {
        crate::ml_bridge::find_python(None, &crate::ml_bridge::tools_dir())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "python".to_string())
    }

    fn stub_ml_worker_py() -> &'static [u8] {
        br#"import json, os, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    rid = req["id"]
    m = req["method"]
    if m == "ping":
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"ok": True, "pid": os.getpid()}}), flush=True)
    elif m == "shutdown":
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": {"ok": True, "shutdown": True}}), flush=True)
        break
"#
    }

    fn build_base_pack_zip_bytes() -> Vec<u8> {
        build_test_zip(
            &[
                ("tools/v3/__init__.py", b"", 0),
                ("tools/v3/ml_worker.py", stub_ml_worker_py(), 8),
                ("base_suite/best.pt", b"SYNTH_BASE_WEIGHTS_V1", 8),
                (
                    "base_suite/corpus.json",
                    br#"{"vocab":["<pad>","1girl","solo"],"rows":[]}"#,
                    8,
                ),
                (
                    "base_suite/active_meta.json",
                    br#"{"mode":"base","schema_version":1,"label":"Danbooru Base (Taste-Free)"}"#,
                    0,
                ),
                ("tags/danbooru.csv", b"1girl,0,100000,\n", 8),
            ],
            false,
        )
    }

    fn has_any_partial_or_staging(dir: &Path) -> bool {
        if !dir.exists() {
            return false;
        }
        for entry in walkdir::WalkDir::new(dir).into_iter().flatten() {
            let name = entry.file_name().to_string_lossy();
            if name.ends_with(".part") || name.starts_with(".staging_") {
                return true;
            }
        }
        false
    }

    async fn spawn_static_http_server(
        routes: HashMap<String, Vec<u8>>,
    ) -> (
        String,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering as AtOrd};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = crate::bind_test_loopback_listener();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        let routes = Arc::new(routes);

        let handle = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let hits_req = Arc::clone(&hits_c);
                let routes_req = Arc::clone(&routes);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    hits_req.fetch_add(1, AtOrd::SeqCst);
                    let req_line = String::from_utf8_lossy(&buf[..n]);
                    let path = req_line
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    if let Some(body) = routes_req.get(&path) {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(body).await;
                    } else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });

        (format!("http://{addr}"), hits, handle)
    }

    #[test]
    fn inspect_environment_enforces_strict_discovery_precedence_and_custom_python_error() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("appdata");
        let exe_dir = dir.path().join("exe");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(&exe_dir).unwrap();

        let py_name = if cfg!(windows) {
            "python.exe"
        } else {
            "python"
        };

        // 1. Clean uninstalled workspace (dev fallback disabled)
        let base_cfg = ComposerConfig {
            app_data_dir: app_dir.clone(),
            exe_dir_override: Some(exe_dir.clone()),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(false),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let st_empty = inspect_environment(&base_cfg);
        assert!(!st_empty.ready);
        assert!(st_empty.missing_runtime);
        assert!(st_empty.missing_base_pack);
        assert!(st_empty.python_path.is_none());
        assert!(st_empty.custom_python_error.is_none());

        // 2. Seed AppData portable runtime
        let app_py = app_dir.join("ai-composer").join("runtime").join(py_name);
        fs::create_dir_all(app_py.parent().unwrap()).unwrap();
        fs::write(&app_py, b"app-py").unwrap();
        let st_app = inspect_environment(&base_cfg);
        assert_eq!(st_app.python_path.as_deref(), Some(app_py.as_path()));
        assert_eq!(
            st_app.runtime_provenance,
            Some(RuntimeProvenance::PortableAppData)
        );

        // 3. Seed beside-exe portable runtime -> must beat AppData
        let exe_py = exe_dir.join("ai-composer").join("runtime").join(py_name);
        fs::create_dir_all(exe_py.parent().unwrap()).unwrap();
        fs::write(&exe_py, b"exe-py").unwrap();
        let st_exe = inspect_environment(&base_cfg);
        assert_eq!(st_exe.python_path.as_deref(), Some(exe_py.as_path()));
        assert_eq!(
            st_exe.runtime_provenance,
            Some(RuntimeProvenance::PortableBesideExe)
        );

        // 4. Invalid explicit python_override -> MUST surface error and NEVER fall back to exe/app python!
        let bad_cfg = ComposerConfig {
            python_override: Some(
                dir.path()
                    .join("missing_py.exe")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ..base_cfg.clone()
        };
        let st_bad = inspect_environment(&bad_cfg);
        assert!(!st_bad.ready);
        assert!(st_bad.python_path.is_none());
        assert!(st_bad.runtime_provenance.is_none());
        assert!(
            st_bad
                .custom_python_error
                .as_deref()
                .is_some_and(|m| m.contains("does not exist")),
            "expected invalid custom python error, got {:?}",
            st_bad.custom_python_error
        );

        // 5. Valid explicit python_override -> beats beside-exe with CustomPython provenance
        let custom_py = dir.path().join("custom_python.exe");
        fs::write(&custom_py, b"custom-py").unwrap();
        let custom_cfg = ComposerConfig {
            python_override: Some(custom_py.to_string_lossy().into_owned()),
            ..base_cfg
        };
        let st_custom = inspect_environment(&custom_cfg);
        assert_eq!(st_custom.python_path.as_deref(), Some(custom_py.as_path()));
        assert_eq!(
            st_custom.runtime_provenance,
            Some(RuntimeProvenance::CustomPython)
        );
        assert!(st_custom.custom_python_error.is_none());
    }

    #[test]
    fn inspect_environment_detects_nvidia_tier_and_read_only_exe_dir() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("appdata");
        let writable_exe = dir.path().join("portable_exe");
        let blocker_file = dir.path().join("not_a_dir");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(&writable_exe).unwrap();
        fs::write(&blocker_file, b"file").unwrap();

        let cuda_cfg = ComposerConfig {
            app_data_dir: app_dir.clone(),
            exe_dir_override: Some(writable_exe),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(true),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let st_cuda = inspect_environment(&cuda_cfg);
        assert!(st_cuda.nvidia_gpu_detected);
        assert_eq!(st_cuda.recommended_tier, RuntimeTier::Cuda);
        assert!(st_cuda.beside_exe_writable);
        assert_eq!(st_cuda.default_install_target, InstallTarget::AppData);

        let cpu_ro_cfg = ComposerConfig {
            app_data_dir: app_dir,
            exe_dir_override: Some(blocker_file.join("locked_program_files")),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(false),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let st_cpu = inspect_environment(&cpu_ro_cfg);
        assert!(!st_cpu.nvidia_gpu_detected);
        assert_eq!(st_cpu.recommended_tier, RuntimeTier::Cpu);
        assert!(!st_cpu.beside_exe_writable);
        assert_eq!(st_cpu.default_install_target, InstallTarget::AppData);
    }

    #[tokio::test]
    async fn bootstrap_downloads_multipart_shards_verifies_sha256_health_checks_and_swaps_atomically(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("appdata");
        let exe_dir = dir.path().join("exe");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(&exe_dir).unwrap();

        let full_zip = build_base_pack_zip_bytes();
        let split = full_zip.len() / 2;
        let part1 = full_zip[..split].to_vec();
        let part2 = full_zip[split..].to_vec();

        let manifest = ReleasePackManifest {
            version: env!("CARGO_PKG_VERSION").to_string(),
            base_pack: PackDescriptor {
                id: "ai-composer-base-pack".to_string(),
                label: "Base Pack".to_string(),
                total_bytes: full_zip.len() as u64,
                sha256: sha256_bytes(&full_zip),
                shards: vec![
                    PackShard {
                        file_name: "base-pack.zip.001".to_string(),
                        size_bytes: part1.len() as u64,
                        sha256: sha256_bytes(&part1),
                    },
                    PackShard {
                        file_name: "base-pack.zip.002".to_string(),
                        size_bytes: part2.len() as u64,
                        sha256: sha256_bytes(&part2),
                    },
                ],
            },
            runtime_cpu: ReleasePackManifest::embedded_default().runtime_cpu,
            runtime_cuda: ReleasePackManifest::embedded_default().runtime_cuda,
        };
        let manifest_path = dir.path().join("manifest.json");
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let mut routes = HashMap::new();
        routes.insert("/base-pack.zip.001".to_string(), part1);
        routes.insert("/base-pack.zip.002".to_string(), part2);
        let (base_url, hits, srv) = spawn_static_http_server(routes).await;

        let cfg = ComposerConfig {
            app_data_dir: app_dir.clone(),
            exe_dir_override: Some(exe_dir),
            python_override: Some(test_host_python()),
            release_base_url: Some(base_url),
            bootstrap_manifest_path: Some(manifest_path),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(false),
            query_gpu_in_monitor: false,
            ..Default::default()
        };

        let svc = crate::composer::AiComposerService::new(cfg.clone());
        assert!(!svc.environment_status().ready);
        assert!(svc.environment_status().missing_base_pack);
        assert!(!svc.environment_status().missing_runtime);

        let stages = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(f64, String)>::new()));
        let stages_c = std::sync::Arc::clone(&stages);
        let sink = crate::traits::FnProgress::new(move |_, pct, stage| {
            stages_c.lock().unwrap().push((pct, stage.to_string()));
        });

        let res = svc
            .bootstrap_from_release(
                RuntimeTier::Cpu,
                InstallTarget::AppData,
                Some(&sink),
                CancellationToken::new(),
            )
            .await
            .expect("sharded bootstrap should succeed");
        srv.abort();

        assert!(!res.already_ready);
        assert!(res.health_checked);
        assert!(res.worker_pid.is_some());
        assert_eq!(
            res.installed_packs,
            vec!["ai-composer-base-pack".to_string()]
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(!has_any_partial_or_staging(&res.target_root));
        assert!(res.target_root.join("base_suite/best.pt").is_file());
        assert!(res.target_root.join("tools/v3/ml_worker.py").is_file());
        assert!(res.target_root.join("tags/danbooru.csv").is_file());
        assert!(res.target_root.join("manifest.json").is_file());

        let after = svc.environment_status();
        assert!(after.ready);
        assert!(!after.missing_base_pack);
        assert!(!stages.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn bootstrap_rejects_tampered_sha256_and_cleans_up_part_files() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("appdata");
        let exe_dir = dir.path().join("exe");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(&exe_dir).unwrap();

        let good_zip = build_base_pack_zip_bytes();
        let mut tampered_zip = good_zip.clone();
        tampered_zip[10] ^= 0xAA;

        let manifest = ReleasePackManifest {
            version: env!("CARGO_PKG_VERSION").to_string(),
            base_pack: PackDescriptor {
                id: "ai-composer-base-pack".to_string(),
                label: "Base Pack".to_string(),
                total_bytes: good_zip.len() as u64,
                sha256: sha256_bytes(&good_zip),
                shards: vec![PackShard {
                    file_name: "base-pack.zip".to_string(),
                    size_bytes: good_zip.len() as u64,
                    sha256: sha256_bytes(&good_zip),
                }],
            },
            runtime_cpu: ReleasePackManifest::embedded_default().runtime_cpu,
            runtime_cuda: ReleasePackManifest::embedded_default().runtime_cuda,
        };
        let manifest_path = dir.path().join("manifest.json");
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let mut routes = HashMap::new();
        routes.insert("/base-pack.zip".to_string(), tampered_zip);
        let (base_url, _hits, srv) = spawn_static_http_server(routes).await;

        let cfg = ComposerConfig {
            app_data_dir: app_dir.clone(),
            exe_dir_override: Some(exe_dir),
            python_override: Some(test_host_python()),
            release_base_url: Some(base_url),
            bootstrap_manifest_path: Some(manifest_path),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(false),
            query_gpu_in_monitor: false,
            ..Default::default()
        };

        let svc = crate::composer::AiComposerService::new(cfg);
        let err = svc
            .bootstrap_from_release(
                RuntimeTier::Cpu,
                InstallTarget::AppData,
                None,
                CancellationToken::new(),
            )
            .await
            .expect_err("tampered archive must be rejected");
        srv.abort();

        assert!(
            err.to_string().contains("SHA-256"),
            "expected SHA-256 error, got {err}"
        );
        let pack_root = app_dir.join("ai-composer");
        assert!(!has_any_partial_or_staging(&pack_root));
        assert!(!pack_root.join("base_suite").exists());
    }

    #[tokio::test]
    async fn bootstrap_mid_stream_cancel_leaves_zero_partial_files() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("appdata");
        let exe_dir = dir.path().join("exe");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(&exe_dir).unwrap();

        let listener = crate::bind_test_loopback_listener();
        let addr = listener.local_addr().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();

        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req = [0u8; 1024];
                let _ = sock.read(&mut req).await;
                let hdr = "HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\n\r\n";
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&vec![0x42u8; 4096]).await;
                let _ = sock.flush().await;
                let _ = started_tx.send(());
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });

        let manifest = ReleasePackManifest {
            version: env!("CARGO_PKG_VERSION").to_string(),
            base_pack: PackDescriptor {
                id: "ai-composer-base-pack".to_string(),
                label: "Base Pack".to_string(),
                total_bytes: 1_048_576,
                sha256: "a".repeat(64),
                shards: vec![PackShard {
                    file_name: "slow.zip".to_string(),
                    size_bytes: 1_048_576,
                    sha256: "a".repeat(64),
                }],
            },
            runtime_cpu: ReleasePackManifest::embedded_default().runtime_cpu,
            runtime_cuda: ReleasePackManifest::embedded_default().runtime_cuda,
        };
        let manifest_path = dir.path().join("manifest.json");
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let cfg = ComposerConfig {
            app_data_dir: app_dir.clone(),
            exe_dir_override: Some(exe_dir),
            python_override: Some(test_host_python()),
            release_base_url: Some(format!("http://{addr}")),
            bootstrap_manifest_path: Some(manifest_path),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(false),
            query_gpu_in_monitor: false,
            ..Default::default()
        };

        let svc = std::sync::Arc::new(crate::composer::AiComposerService::new(cfg));
        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        let svc_c = std::sync::Arc::clone(&svc);
        let task = tokio::spawn(async move {
            svc_c
                .bootstrap_from_release(RuntimeTier::Cpu, InstallTarget::AppData, None, cancel)
                .await
        });

        let _ = started_rx.await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        cancel_trigger.cancel();

        let err = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("cancel must abort promptly")
            .unwrap()
            .expect_err("cancelled bootstrap must return Err");
        srv.abort();

        assert!(err.to_string().to_lowercase().contains("cancel"));
        let pack_root = app_dir.join("ai-composer");
        assert!(!has_any_partial_or_staging(&pack_root));
        assert!(!pack_root.join("base_suite").exists());
    }

    #[tokio::test]
    async fn bootstrap_offline_zip_import_verifies_sha256_and_rejects_tampered_zip() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("appdata");
        let exe_dir = dir.path().join("portable_exe");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(&exe_dir).unwrap();

        let good_zip = build_base_pack_zip_bytes();
        let good_path = dir.path().join("offline_base.zip");
        fs::write(&good_path, &good_zip).unwrap();

        let mut bad_zip = good_zip.clone();
        bad_zip[5] ^= 0x55;
        let bad_path = dir.path().join("tampered_base.zip");
        fs::write(&bad_path, &bad_zip).unwrap();

        let manifest = ReleasePackManifest {
            version: env!("CARGO_PKG_VERSION").to_string(),
            base_pack: PackDescriptor {
                id: "ai-composer-base-pack".to_string(),
                label: "Base Pack".to_string(),
                total_bytes: good_zip.len() as u64,
                sha256: sha256_bytes(&good_zip),
                shards: vec![PackShard {
                    file_name: "offline_base.zip".to_string(),
                    size_bytes: good_zip.len() as u64,
                    sha256: sha256_bytes(&good_zip),
                }],
            },
            runtime_cpu: ReleasePackManifest::embedded_default().runtime_cpu,
            runtime_cuda: ReleasePackManifest::embedded_default().runtime_cuda,
        };
        let manifest_path = dir.path().join("manifest.json");
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();

        let cfg = ComposerConfig {
            app_data_dir: app_dir.clone(),
            exe_dir_override: Some(exe_dir.clone()),
            python_override: Some(test_host_python()),
            bootstrap_manifest_path: Some(manifest_path),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(false),
            query_gpu_in_monitor: false,
            ..Default::default()
        };
        let svc = crate::composer::AiComposerService::new(cfg);

        // Tampered zip rejected
        let bad_err = svc
            .import_offline_packs(
                vec![bad_path],
                InstallTarget::BesideExe,
                None,
                CancellationToken::new(),
            )
            .await
            .expect_err("tampered offline zip must fail");
        assert!(bad_err.to_string().contains("SHA-256"));
        assert!(!has_any_partial_or_staging(&exe_dir.join("ai-composer")));

        // Valid zip imported beside exe
        let ok = svc
            .import_offline_packs(
                vec![good_path],
                InstallTarget::BesideExe,
                None,
                CancellationToken::new(),
            )
            .await
            .expect("valid offline zip should install beside exe");
        assert_eq!(ok.target_root, exe_dir.join("ai-composer"));
        assert!(ok.health_checked);
        assert!(!has_any_partial_or_staging(&ok.target_root));
        assert!(svc.environment_status().ready);
    }

    #[tokio::test]
    async fn bootstrap_bypasses_network_when_prebundled_beside_exe() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("appdata");
        let exe_dir = dir.path().join("full_offline_install");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(exe_dir.join("ai-composer/runtime")).unwrap();
        fs::create_dir_all(exe_dir.join("ai-composer/tools/v3")).unwrap();
        fs::create_dir_all(exe_dir.join("ai-composer/base_suite")).unwrap();

        let py_name = if cfg!(windows) {
            "python.exe"
        } else {
            "python"
        };
        fs::write(exe_dir.join("ai-composer/runtime").join(py_name), b"py").unwrap();
        fs::write(
            exe_dir.join("ai-composer/tools/v3/ml_worker.py"),
            stub_ml_worker_py(),
        )
        .unwrap();
        fs::write(exe_dir.join("ai-composer/base_suite/best.pt"), b"weights").unwrap();
        fs::write(exe_dir.join("ai-composer/base_suite/corpus.json"), b"{}").unwrap();

        let (base_url, hits, srv) = spawn_static_http_server(HashMap::new()).await;
        let cfg = ComposerConfig {
            app_data_dir: app_dir,
            exe_dir_override: Some(exe_dir),
            release_base_url: Some(base_url),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(true),
            query_gpu_in_monitor: false,
            ..Default::default()
        };

        let svc = crate::composer::AiComposerService::new(cfg);
        let st = svc.environment_status();
        assert!(st.ready);
        assert_eq!(
            st.runtime_provenance,
            Some(RuntimeProvenance::PortableBesideExe)
        );

        let res = svc
            .bootstrap_from_release(
                RuntimeTier::Cuda,
                InstallTarget::AppData,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        srv.abort();

        assert!(res.already_ready);
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "pre-bundled layout must make zero network requests"
        );
    }

    #[test]
    fn embedded_dev_manifest_reflects_cargo_pkg_version() {
        let pkg_ver = env!("CARGO_PKG_VERSION");
        let manifest = ReleasePackManifest::embedded_default();
        assert_eq!(manifest.version, pkg_ver);
        let ver_tag = format!("v{pkg_ver}.zip");
        for pack in manifest.all_packs() {
            assert!(
                !pack.shards.is_empty(),
                "pack `{}` must have at least one shard",
                pack.id
            );
            assert!(
                pack.shards[0].file_name.ends_with(&ver_tag),
                "expected shard `{}` to reference `{ver_tag}`",
                pack.shards[0].file_name
            );
        }
    }

    #[tokio::test]
    async fn load_manifest_and_installers_reject_invalid_explicit_manifest_without_silent_fallback()
    {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("appdata");
        let exe_dir = dir.path().join("exe");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(&exe_dir).unwrap();

        let bad_manifest = dir.path().join("corrupt_manifest.json");
        fs::write(&bad_manifest, b"{ not valid json").unwrap();
        let missing_manifest = dir.path().join("does_not_exist.json");
        let dummy_zip = dir.path().join("dummy.zip");
        fs::write(&dummy_zip, build_base_pack_zip_bytes()).unwrap();

        for path in [&bad_manifest, &missing_manifest] {
            let cfg = ComposerConfig {
                app_data_dir: app_dir.clone(),
                exe_dir_override: Some(exe_dir.clone()),
                bootstrap_manifest_path: Some(path.clone()),
                disable_dev_fallback: true,
                nvidia_gpu_override: Some(false),
                query_gpu_in_monitor: false,
                ..Default::default()
            };

            let err = load_manifest(&cfg).expect_err("invalid explicit manifest must return Err");
            assert!(
                err.to_string().contains("bootstrap manifest"),
                "expected actionable manifest error, got: {err}"
            );

            let env = inspect_environment(&cfg);
            assert!(
                env.manifest_error.is_some(),
                "inspect_environment should surface manifest_error"
            );

            let svc = crate::composer::AiComposerService::new(cfg);
            let rel_err = svc
                .bootstrap_from_release(
                    RuntimeTier::Cpu,
                    InstallTarget::AppData,
                    None,
                    CancellationToken::new(),
                )
                .await
                .expect_err("install_from_release must not fall back on invalid explicit manifest");
            assert!(
                rel_err.to_string().contains("bootstrap manifest"),
                "unexpected release error: {rel_err}"
            );

            let off_err = svc
                .import_offline_packs(
                    vec![dummy_zip.clone()],
                    InstallTarget::AppData,
                    None,
                    CancellationToken::new(),
                )
                .await
                .expect_err("import_offline_packs must not fall back on invalid explicit manifest");
            assert!(
                off_err.to_string().contains("bootstrap manifest"),
                "unexpected offline error: {off_err}"
            );
        }
    }

    #[tokio::test]
    async fn bootstrap_and_offline_import_fail_fast_on_placeholder_zero_sha256_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let app_dir = dir.path().join("appdata");
        let exe_dir = dir.path().join("exe");
        fs::create_dir_all(&app_dir).unwrap();
        fs::create_dir_all(&exe_dir).unwrap();

        let placeholder_manifest = dir.path().join("placeholder_manifest.json");
        fs::write(
            &placeholder_manifest,
            serde_json::to_string_pretty(&ReleasePackManifest::embedded_default()).unwrap(),
        )
        .unwrap();

        let dummy_zip = dir.path().join("dummy_offline.zip");
        fs::write(&dummy_zip, build_base_pack_zip_bytes()).unwrap();

        let (base_url, hits, srv) = spawn_static_http_server(HashMap::new()).await;
        let cfg = ComposerConfig {
            app_data_dir: app_dir.clone(),
            exe_dir_override: Some(exe_dir),
            release_base_url: Some(base_url),
            bootstrap_manifest_path: Some(placeholder_manifest),
            disable_dev_fallback: true,
            nvidia_gpu_override: Some(false),
            query_gpu_in_monitor: false,
            ..Default::default()
        };

        let svc = crate::composer::AiComposerService::new(cfg);

        // 1. Release download must fail fast with 0 HTTP hits and 0 staging dirs
        let rel_err = svc
            .bootstrap_from_release(
                RuntimeTier::Cpu,
                InstallTarget::AppData,
                None,
                CancellationToken::new(),
            )
            .await
            .expect_err(
                "placeholder all-zero SHA-256 manifest must fail fast in install_from_release",
            );
        srv.abort();

        let rel_msg = rel_err.to_string();
        assert!(
            rel_msg.contains("placeholder all-zero SHA-256")
                && rel_msg.contains("COMFYVIEW_EMBEDDED_MANIFEST_PATH"),
            "expected actionable placeholder manifest error, got: {rel_msg}"
        );
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "placeholder manifest fail-fast must make zero HTTP requests"
        );
        assert!(!app_dir.join("ai-composer").exists());

        // 2. Offline import must also fail fast before staging or extracting
        let off_err = svc
            .import_offline_packs(
                vec![dummy_zip],
                InstallTarget::AppData,
                None,
                CancellationToken::new(),
            )
            .await
            .expect_err(
                "placeholder all-zero SHA-256 manifest must fail fast in import_offline_packs",
            );
        let off_msg = off_err.to_string();
        assert!(
            off_msg.contains("placeholder all-zero SHA-256")
                && off_msg.contains("COMFYVIEW_EMBEDDED_MANIFEST_PATH"),
            "expected actionable placeholder manifest error, got: {off_msg}"
        );
        assert!(!app_dir.join("ai-composer").exists());
    }
}
