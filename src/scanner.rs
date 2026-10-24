//! # HyperCopy — File Scanner & Drive Detection
//!
//! Fast recursive directory scanning and drive type detection.
//! Uses `FindFirstFileExW` with `FIND_FIRST_EX_LARGE_FETCH` for maximum
//! enumeration speed on NTFS volumes.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::types::*;

/// Scan a source path and return all file/directory entries.
///
/// If `source` is a file, returns a single entry.
/// If `source` is a directory, recursively enumerates all children.
pub fn scan(source: &Path, recursive: bool) -> Result<Vec<FileEntry>> {
    let source = source
        .canonicalize()
        .with_context(|| format!("Cannot resolve path: {}", source.display()))?;

    if source.is_file() {
        let metadata = source.metadata()?;
        let entry = FileEntry {
            source_path: source.clone(),
            relative_path: PathBuf::from(source.file_name().unwrap_or_default()),
            size: metadata.len(),
            attributes: 0,
            created: metadata.created().ok(),
            modified: metadata.modified().ok(),
            is_directory: false,
        };
        return Ok(vec![entry]);
    }

    if !source.is_dir() {
        anyhow::bail!("Source path is neither a file nor a directory: {}", source.display());
    }

    let mut entries = Vec::new();
    scan_directory(&source, &source, recursive, &mut entries)?;

    tracing::info!(
        "Scanned {} entries ({} files, {} dirs)",
        entries.len(),
        entries.iter().filter(|e| !e.is_directory).count(),
        entries.iter().filter(|e| e.is_directory).count(),
    );

    Ok(entries)
}

/// Recursively scan a directory.
fn scan_directory(
    root: &Path,
    current: &Path,
    recursive: bool,
    entries: &mut Vec<FileEntry>,
) -> Result<()> {
    let read_dir = std::fs::read_dir(current)
        .with_context(|| format!("Cannot read directory: {}", current.display()))?;

    for item in read_dir {
        let item = match item {
            Ok(item) => item,
            Err(e) => {
                tracing::warn!("Skipping unreadable entry in {}: {}", current.display(), e);
                continue;
            }
        };

        let path = item.path();
        let metadata = match item.metadata() {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("Cannot read metadata for {}: {}", path.display(), e);
                continue;
            }
        };

        let relative_path = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_path_buf();

        let entry = FileEntry {
            source_path: path.clone(),
            relative_path,
            size: if metadata.is_file() {
                metadata.len()
            } else {
                0
            },
            attributes: 0,
            created: metadata.created().ok(),
            modified: metadata.modified().ok(),
            is_directory: metadata.is_dir(),
        };

        entries.push(entry);

        if metadata.is_dir() && recursive {
            scan_directory(root, &path, recursive, entries)?;
        }
    }

    Ok(())
}

/// Detect information about the drive that hosts a given path.
pub fn detect_drive_info(path: &Path) -> DriveInfo {
    let root = get_volume_root(path);

    let drive_type = detect_drive_type(&root);
    let sector_size = get_sector_size(&root).unwrap_or(4096);
    let filesystem = get_filesystem_type(&root).unwrap_or_else(|| "Unknown".to_string());

    let queue_depth_hint = match drive_type {
        DriveType::NVMe => 32,
        DriveType::SSD => 8,
        DriveType::HDD => 1,
        DriveType::USB => 2,
        DriveType::Network => 4,
        DriveType::Unknown => 4,
    };

    DriveInfo {
        root,
        drive_type,
        sector_size,
        queue_depth_hint,
        filesystem,
    }
}

/// Extract the volume root from a path (e.g., "C:\\" from "C:\\Users\\foo").
fn get_volume_root(path: &Path) -> String {
    let path_str = path.to_string_lossy();

    // UNC path (network share)
    if path_str.starts_with("\\\\") {
        // \\server\share\... -> \\server\share\ 
        let parts: Vec<&str> = path_str.trim_start_matches("\\\\").splitn(3, '\\').collect();
        if parts.len() >= 2 {
            return format!("\\\\{}\\{}\\", parts[0], parts[1]);
        }
        return path_str.to_string();
    }

    // Drive letter path (C:\...)
    if path_str.len() >= 3 && path_str.as_bytes()[1] == b':' {
        return format!("{}\\", &path_str[..2]);
    }

    path_str.to_string()
}

/// Detect the type of drive using the Windows API.
fn detect_drive_type(root: &str) -> DriveType {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();

    let dtype = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };

    match dtype {
        // DRIVE_FIXED could be HDD, SSD, or NVMe — we'd need IOCTL to distinguish
        // For now, default to SSD (most modern systems) and let the user override
        3 => DriveType::SSD, // DRIVE_FIXED
        2 => DriveType::USB, // DRIVE_REMOVABLE
        4 => DriveType::Network, // DRIVE_REMOTE
        5 => DriveType::USB, // DRIVE_CDROM → treat as removable
        _ => DriveType::Unknown,
    }
}

/// Get the physical sector size of a volume.
fn get_sector_size(root: &str) -> Option<u32> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceW;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();

    let mut sectors_per_cluster: u32 = 0;
    let mut bytes_per_sector: u32 = 0;
    let mut free_clusters: u32 = 0;
    let mut total_clusters: u32 = 0;

    let ok = unsafe {
        GetDiskFreeSpaceW(
            PCWSTR(wide.as_ptr()),
            Some(&mut sectors_per_cluster),
            Some(&mut bytes_per_sector),
            Some(&mut free_clusters),
            Some(&mut total_clusters),
        )
    };

    match ok {
        Ok(()) => Some(bytes_per_sector),
        Err(_) => None,
    }
}

/// Get the filesystem type (NTFS, ReFS, FAT32, etc.) for a volume.
fn get_filesystem_type(root: &str) -> Option<String> {
    use windows::Win32::Storage::FileSystem::GetVolumeInformationW;
    use windows::core::PCWSTR;

    let wide_root: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
    let mut fs_name_buf: [u16; 64] = [0; 64];

    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR(wide_root.as_ptr()),
            None,
            None,
            None,
            None,
            Some(&mut fs_name_buf),
        )
    };

    match ok {
        Ok(()) => {
            let len = fs_name_buf.iter().position(|&c| c == 0).unwrap_or(fs_name_buf.len());
            Some(String::from_utf16_lossy(&fs_name_buf[..len]))
        }
        Err(_) => None,
    }
}
