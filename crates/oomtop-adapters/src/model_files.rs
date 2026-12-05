//! Model files on disk (SPEC §8.2, §10): load estimates from headers only — never the weights.
//! `.gguf` (and extension-less Ollama blobs with GGUF magic) → header parse + KV estimate. The header is
//! read incrementally (256 KiB, then ×4 up to a 32 MiB cap) and reading stops as soon as the dimensions are
//! known — they precede the tokenizer arrays, so a typical file costs one 256 KiB read, not 32 MiB;
//! model directories → Σ weight file sizes with dims from `config.json` (HF / MLX layout) or the 1.2×
//! fallback; a directory holding exactly one GGUF uses that file's header.

use crate::AdapterError;
use oomtop_core::model_estimate::{
    estimate_llm, estimate_safetensors_llm, estimate_unknown, parse_gguf_header, GgufMeta, KvParams, LlmDims,
    ModelEstimate,
};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Most header bytes ever read from a GGUF file.
pub const GGUF_HEADER_BYTES: u64 = 32 * 1024 * 1024;
/// First read of a GGUF header; each further read quadruples the buffer up to [`GGUF_HEADER_BYTES`].
pub const GGUF_FIRST_READ: u64 = 256 * 1024;

fn io(p: &Path, e: std::io::Error) -> AdapterError {
    AdapterError::Io(format!("{}: {e}", p.display()))
}

fn is_gguf(path: &Path) -> bool {
    if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("gguf")) {
        return true;
    }
    // Ollama blobs are GGUF without an extension; sniff the magic.
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .map(|_| &magic == b"GGUF")
        .unwrap_or(false)
}

/// File size plus the parsed GGUF header (`None` when the file is not GGUF or the header is unusable).
pub fn read_gguf_meta(path: &Path) -> Result<(u64, Option<GgufMeta>), AdapterError> {
    read_gguf_meta_counted(path).map(|(size, meta, _)| (size, meta))
}

/// True once a (possibly truncated) header holds everything the estimators use.
fn has_llm_dims(m: &GgufMeta) -> bool {
    LlmDims::from_gguf(m).is_some() && m.context_length().is_some()
}

/// [`read_gguf_meta`] plus the number of header bytes that were read (the buffer's final size).
///
/// The buffer grows in exact steps and the header is re-parsed after each; reading stops when the header
/// is complete, when the LLM dimensions are present (`GgufMeta::truncated` then stays set: the tokenizer
/// arrays after them were not read), at end of file, or at the [`GGUF_HEADER_BYTES`] cap.
pub fn read_gguf_meta_counted(path: &Path) -> Result<(u64, Option<GgufMeta>, usize), AdapterError> {
    let meta = std::fs::metadata(path).map_err(|e| io(path, e))?;
    if !meta.is_file() {
        return Err(AdapterError::Decode(format!("{}: not a file", path.display())));
    }
    if !is_gguf(path) {
        return Ok((meta.len(), None, 0));
    }
    let mut f = std::fs::File::open(path).map_err(|e| io(path, e))?;
    let cap = GGUF_HEADER_BYTES.min(meta.len()) as usize;
    let mut want = (GGUF_FIRST_READ as usize).min(cap);
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let mut filled = buf.len();
        buf.reserve_exact(want - filled);
        buf.resize(want, 0);
        while filled < want {
            match f.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(io(path, e)),
            }
        }
        let eof = filled < want;
        buf.truncate(filled);
        let parsed = match parse_gguf_header(&buf) {
            Ok(m) => m,
            Err(_) => return Ok((meta.len(), None, filled)),
        };
        if !parsed.truncated || has_llm_dims(&parsed) || eof || want >= cap {
            return Ok((meta.len(), Some(parsed), filled));
        }
        want = want.saturating_mul(4).min(cap);
    }
}

fn weight_files_in(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, u64)>) {
    if depth > 6 || out.len() > 4096 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(md) = std::fs::metadata(&p) else { continue };
        if md.is_dir() {
            weight_files_in(&p, depth + 1, out);
        } else if md.is_file()
            && p.extension().is_some_and(|x| {
                let x = x.to_ascii_lowercase();
                x == "safetensors"
                    || x == "gguf"
                    || x == "bin"
                    || x == "pt"
                    || x == "pth"
                    || x == "ckpt"
                    || x == "npz"
            })
        {
            out.push((p, md.len()));
        }
    }
}

/// Estimates what loading `path` (a file or a model directory) needs.
pub fn estimate_model_file(path: &Path, kv: &KvParams) -> Result<ModelEstimate, AdapterError> {
    let meta = std::fs::metadata(path).map_err(|e| io(path, e))?;
    if meta.is_dir() {
        let mut files = Vec::new();
        weight_files_in(path, 0, &mut files);
        let ggufs: Vec<&(PathBuf, u64)> = files
            .iter()
            .filter(|(p, _)| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("gguf")))
            .collect();
        if ggufs.len() == 1 {
            return estimate_model_file(&ggufs[0].0, kv);
        }
        let total: u64 = files.iter().map(|(_, s)| s).sum();
        if total == 0 {
            return Err(AdapterError::Decode(format!(
                "{}: no weight files",
                path.display()
            )));
        }
        // HF / MLX layout: dims from config.json when present (small file, read whole).
        let config = path.join("config.json");
        let cfg_text = std::fs::metadata(&config)
            .ok()
            .filter(|m| m.is_file() && m.len() <= 1024 * 1024)
            .and_then(|_| std::fs::read_to_string(&config).ok());
        return Ok(match cfg_text {
            Some(c) => estimate_safetensors_llm(total, Some(&c), kv),
            None => estimate_unknown(total),
        });
    }
    let (size, gguf) = read_gguf_meta(path)?;
    Ok(match gguf {
        Some(m) => estimate_llm(size, Some(&m), kv),
        None => estimate_unknown(size),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal GGUF v3 header with the llama dims the estimator needs.
    pub(crate) fn tiny_gguf() -> Vec<u8> {
        fn kv_u32(out: &mut Vec<u8>, k: &str, v: u32) {
            out.extend_from_slice(&(k.len() as u64).to_le_bytes());
            out.extend_from_slice(k.as_bytes());
            out.extend_from_slice(&4u32.to_le_bytes()); // UINT32
            out.extend_from_slice(&v.to_le_bytes());
        }
        let mut b = b"GGUF".to_vec();
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes()); // tensors
        b.extend_from_slice(&6u64.to_le_bytes()); // kv count
        let arch = "general.architecture";
        b.extend_from_slice(&(arch.len() as u64).to_le_bytes());
        b.extend_from_slice(arch.as_bytes());
        b.extend_from_slice(&8u32.to_le_bytes()); // STRING
        b.extend_from_slice(&5u64.to_le_bytes());
        b.extend_from_slice(b"llama");
        kv_u32(&mut b, "llama.block_count", 32);
        kv_u32(&mut b, "llama.attention.head_count", 32);
        kv_u32(&mut b, "llama.attention.head_count_kv", 8);
        kv_u32(&mut b, "llama.embedding_length", 4096);
        kv_u32(&mut b, "llama.context_length", 8192);
        b
    }

    #[test]
    fn files_and_dirs() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("m.safetensors");
        std::fs::write(&f, vec![0u8; 1000]).unwrap();
        let e = estimate_model_file(&f, &KvParams::default()).unwrap();
        assert_eq!(e.need, 1200);
        assert!(e.fallback);
        let e = estimate_model_file(d.path(), &KvParams::default()).unwrap();
        assert_eq!(e.weights, 1000);
        let g = d.path().join("bad.gguf");
        std::fs::write(&g, b"not a gguf").unwrap();
        assert!(estimate_model_file(&g, &KvParams::default()).unwrap().fallback);
        assert!(estimate_model_file(&d.path().join("missing.gguf"), &KvParams::default()).is_err());
        let empty = tempfile::tempdir().unwrap();
        assert!(estimate_model_file(empty.path(), &KvParams::default()).is_err());
    }

    #[test]
    fn gguf_header_and_blob_sniffing() {
        let d = tempfile::tempdir().unwrap();
        let mut bytes = tiny_gguf();
        bytes.resize(bytes.len() + 4096, 0);
        let g = d.path().join("llama.gguf");
        std::fs::write(&g, &bytes).unwrap();
        let kv = KvParams {
            ctx: Some(4096),
            ..Default::default()
        };
        let e = estimate_model_file(&g, &kv).unwrap();
        assert!(!e.fallback, "{e:?}");
        // 2 × 32 layers × 8 kv heads × 128 dim × 4096 ctx × 2 bytes = 512 MiB
        assert_eq!(e.kv, 512 * 1024 * 1024);
        // Ollama blob: no extension, GGUF magic.
        let blob = d.path().join("sha256-0000");
        std::fs::write(&blob, &bytes).unwrap();
        let (_, m) = read_gguf_meta(&blob).unwrap();
        assert_eq!(m.unwrap().n_layers(), Some(32));
        // A directory with one GGUF uses its header.
        let sub = tempfile::tempdir().unwrap();
        std::fs::write(sub.path().join("only.gguf"), &bytes).unwrap();
        assert!(!estimate_model_file(sub.path(), &kv).unwrap().fallback);
    }

    fn kv_u32(out: &mut Vec<u8>, k: &str, v: u32) {
        out.extend_from_slice(&(k.len() as u64).to_le_bytes());
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&v.to_le_bytes());
    }

    /// A string-array key/value (like `tokenizer.ggml.tokens`) of `n` 6-byte strings.
    fn kv_tokens(out: &mut Vec<u8>, n: u64) {
        let k = "tokenizer.ggml.tokens";
        out.extend_from_slice(&(k.len() as u64).to_le_bytes());
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(&9u32.to_le_bytes()); // ARRAY
        out.extend_from_slice(&8u32.to_le_bytes()); // of STRING
        out.extend_from_slice(&n.to_le_bytes());
        for _ in 0..n {
            out.extend_from_slice(&6u64.to_le_bytes());
            out.extend_from_slice(b"tokens");
        }
    }

    fn header(kv_count: u64) -> Vec<u8> {
        let mut b = b"GGUF".to_vec();
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&kv_count.to_le_bytes());
        let arch = "general.architecture";
        b.extend_from_slice(&(arch.len() as u64).to_le_bytes());
        b.extend_from_slice(arch.as_bytes());
        b.extend_from_slice(&8u32.to_le_bytes());
        b.extend_from_slice(&5u64.to_le_bytes());
        b.extend_from_slice(b"llama");
        b
    }

    fn dims(b: &mut Vec<u8>) {
        kv_u32(b, "llama.block_count", 32);
        kv_u32(b, "llama.attention.head_count", 32);
        kv_u32(b, "llama.attention.head_count_kv", 8);
        kv_u32(b, "llama.embedding_length", 4096);
        kv_u32(b, "llama.context_length", 8192);
    }

    /// The header is read in bounded steps and no further than the dimensions need — a multi-GB model used to
    /// cost a 32 MiB read (and a buffer that could double past that) on the sampling path.
    #[test]
    fn gguf_header_is_read_incrementally() {
        let d = tempfile::tempdir().unwrap();
        let first = GGUF_FIRST_READ as usize;
        // 1. usual layout: dimensions, then a 2.8 MiB tokenizer array, then "tensor data"
        let mut b = header(7);
        dims(&mut b);
        kv_tokens(&mut b, 200_000);
        b.resize(b.len() + 4 * 1024 * 1024, 0);
        let usual = d.path().join("usual.gguf");
        std::fs::write(&usual, &b).unwrap();
        let (size, meta, read) = read_gguf_meta_counted(&usual).unwrap();
        assert_eq!(size, b.len() as u64);
        assert_eq!(read, first, "one 256 KiB read");
        let meta = meta.unwrap();
        assert!(meta.truncated, "the tokenizer array was not read");
        assert_eq!((meta.n_layers(), meta.context_length()), (Some(32), Some(8192)));
        let kv = KvParams {
            ctx: Some(4096),
            ..Default::default()
        };
        let e = estimate_model_file(&usual, &kv).unwrap();
        assert!(!e.fallback);
        assert_eq!(e.kv, 512 * 1024 * 1024);
        // 2. dimensions after the tokenizer array: reading goes on, in steps, until they are found
        let mut b = header(7);
        kv_tokens(&mut b, 200_000);
        dims(&mut b);
        let header_len = b.len();
        b.resize(b.len() + 8 * 1024 * 1024, 0);
        let late = d.path().join("late.gguf");
        std::fs::write(&late, &b).unwrap();
        let (_, meta, read) = read_gguf_meta_counted(&late).unwrap();
        assert_eq!(meta.unwrap().n_layers(), Some(32));
        assert!(
            read >= header_len && read <= 4 * 1024 * 1024,
            "{read} for a {header_len}-byte header"
        );
        // 3. a header that never ends stops at the cap
        let mut b = header(2);
        kv_tokens(&mut b, 0);
        let n = b.len();
        b[n - 8..].copy_from_slice(&u64::MAX.to_le_bytes()); // array length: absurd
        let endless = d.path().join("endless.gguf");
        std::fs::write(&endless, &b).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&endless)
            .unwrap()
            .set_len(GGUF_HEADER_BYTES + 5 * 1024 * 1024)
            .unwrap();
        let (_, meta, read) = read_gguf_meta_counted(&endless).unwrap();
        assert_eq!(read as u64, GGUF_HEADER_BYTES);
        assert!(meta.is_some_and(|m| m.truncated && m.n_layers().is_none()));
        assert!(estimate_model_file(&endless, &kv).unwrap().fallback);
        // 4. a file smaller than the first read, and a non-GGUF file
        let small = d.path().join("small.gguf");
        let mut b = header(6);
        dims(&mut b);
        std::fs::write(&small, &b).unwrap();
        let (_, meta, read) = read_gguf_meta_counted(&small).unwrap();
        assert_eq!(read, b.len());
        assert!(!meta.unwrap().truncated);
        let other = d.path().join("x.safetensors");
        std::fs::write(&other, vec![0u8; 100]).unwrap();
        assert_eq!(read_gguf_meta_counted(&other).unwrap(), (100, None, 0));
    }
}
