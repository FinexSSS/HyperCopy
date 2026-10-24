//! # HyperCopy — File Verification (xxHash3)
//!
//! Blazing fast file verification using xxHash3.
//! xxHash3 processes data at ~30 GB/s on modern CPUs, faster than any SSD
//! can deliver data, making verification essentially "free" in terms of
//! wall-clock time overhead.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::Result;
use xxhash_rust::xxh3::Xxh3;

/// Default read buffer size for verification (1 MB).
const VERIFY_BUFFER_SIZE: usize = 1024 * 1024;

/// Compute the xxHash3-64 hash of a file.
///
/// Reads the file in 1 MB chunks to avoid loading the entire file into memory.
pub fn hash_file(path: &Path) -> Result<u64> {
    let mut file = File::open(path)?;
    let mut hasher = Xxh3::new();
    let mut buffer = vec![0u8; VERIFY_BUFFER_SIZE];

    loop {
        let bytes_read = file.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }

    Ok(hasher.digest())
}

/// Compute the xxHash3-64 hash of a byte slice (for in-memory data).
pub fn hash_bytes(data: &[u8]) -> u64 {
    xxhash_rust::xxh3::xxh3_64(data)
}

/// Verify that source and destination files have identical content by
/// comparing their xxHash3 hashes.
///
/// Returns `Ok(true)` if hashes match, `Ok(false)` if they differ.
pub fn verify_files(source: &Path, destination: &Path) -> Result<bool> {
    let src_hash = hash_file(source)?;
    let dst_hash = hash_file(destination)?;

    if src_hash != dst_hash {
        tracing::warn!(
            "Hash mismatch: {} ({:016x}) != {} ({:016x})",
            source.display(),
            src_hash,
            destination.display(),
            dst_hash
        );
    }

    Ok(src_hash == dst_hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hash_bytes_deterministic() {
        let data = b"Hello, HyperCopy!";
        let hash1 = hash_bytes(data);
        let hash2 = hash_bytes(data);
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn test_hash_bytes_different() {
        let data1 = b"Hello, HyperCopy!";
        let data2 = b"Hello, World!";
        assert_ne!(hash_bytes(data1), hash_bytes(data2));
    }
}
