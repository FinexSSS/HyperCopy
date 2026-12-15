//! # HyperCopy — File Scanner & Drive Detection
//!
//! Fast recursive directory scanning and drive type detection.
//! Uses `FindFirstFileExW` with `FIND_FIRST_EX_LARGE_FETCH` for maximum
//! enumeration speed on NTFS volumes.

use std::os::windows::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::types::*;

/// Everything a scan found, and what it could not read.
#[derive(Debug, Default)]
pub struct Scan {
    pub entries: Vec<FileEntry>,
    /// Folders that could not be listed, and items that could not be read. A copy reports
    /// them as failed and goes on with everything else, as Explorer does.
    pub unreadable: Vec<Unreadable>,
}

#[derive(Debug, Clone)]
pub struct Unreadable {
    pub source_path: PathBuf,
    pub relative_path: PathBuf,
    pub error: String,
}

/// Scan a source path and return all file/directory entries, leaving out anything that
/// could not be read (see [`scan_all`]).
pub fn scan(source: &Path, recursive: bool) -> Result<Vec<FileEntry>> {
    Ok(scan_all(source, recursive)?.entries)
}

/// Scan a source path: a file gives one entry, a directory all of its children.
///
/// A junction or directory symlink inside the source is listed as an empty folder and not
/// followed, as Explorer copies it. Following it could copy files from outside the source,
/// loop forever, or have a move delete the files it points to.
pub fn scan_all(source: &Path, recursive: bool) -> Result<Scan> {
    let source = source
        .canonicalize()
        .with_context(|| format!("Cannot resolve path: {}", source.display()))?;

    if source.is_file() {
        let metadata = source.metadata()?;
        let entry = FileEntry {
            source_path: source.clone(),
            relative_path: PathBuf::from(source.file_name().unwrap_or_default()),
            size: metadata.len(),
            attributes: metadata.file_attributes(),
            created: metadata.created().ok(),
            modified: metadata.modified().ok(),
            is_directory: false,
        };
        return Ok(Scan { entries: vec![entry], unreadable: Vec::new() });
    }

    if !source.is_dir() {
        anyhow::bail!("Source path is neither a file nor a directory: {}", source.display());
    }

    let mut scan = Scan::default();
    scan_directory(&source, &source, recursive, &mut scan)?;

    tracing::info!(
        "Scanned {} entries ({} files, {} dirs, {} unreadable)",
        scan.entries.len(),
        scan.entries.iter().filter(|e| !e.is_directory).count(),
        scan.entries.iter().filter(|e| e.is_directory).count(),
        scan.unreadable.len(),
    );

    Ok(scan)
}

/// Recursively scan a directory. Only listing `current` itself is an error; anything below
/// it that cannot be read is recorded in `scan.unreadable`.
fn scan_directory(root: &Path, current: &Path, recursive: bool, scan: &mut Scan) -> Result<()> {
    let read_dir = std::fs::read_dir(current)
        .with_context(|| format!("Cannot read folder {}", current.display()))?;

    for item in read_dir {
        let item = match item {
            Ok(item) => item,
            Err(e) => {
                record_unreadable(root, current, format!("Cannot list folder: {e}"), scan);
                continue;
            }
        };

        let path = item.path();
        let metadata = match item.metadata() {
            Ok(m) => m,
            Err(e) => {
                record_unreadable(root, &path, format!("Cannot read: {e}"), scan);
                continue;
            }
        };

        let relative_path = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_path_buf();

        // Metadata of a directory entry describes a link itself, not what it points to.
        let file_type = metadata.file_type();
        let size = if metadata.is_file() {
            metadata.len()
        } else if file_type.is_symlink_file() {
            // A file symlink is copied as the file it points to.
            std::fs::metadata(&path).map(|target| target.len()).unwrap_or(0)
        } else {
            0
        };

        scan.entries.push(FileEntry {
            source_path: path.clone(),
            relative_path,
            size,
            attributes: metadata.file_attributes(),
            created: metadata.created().ok(),
            modified: metadata.modified().ok(),
            is_directory: metadata.is_dir() || file_type.is_symlink_dir(),
        });

        // `is_dir` is false for a junction or directory symlink, so links are not followed.
        if metadata.is_dir() && recursive {
            scan_subdirectory(root, &path, scan);
        }
    }

    Ok(())
}

/// Scans a subdirectory, recording it as unreadable instead of failing the whole scan.
fn scan_subdirectory(root: &Path, path: &Path, scan: &mut Scan) {
    if let Err(error) = scan_directory(root, path, true, scan) {
        record_unreadable(root, path, format!("{error:#}"), scan);
    }
}

fn record_unreadable(root: &Path, path: &Path, error: String, scan: &mut Scan) {
    tracing::warn!("{}: {}", path.display(), error);
    scan.unreadable.push(Unreadable {
        source_path: path.to_path_buf(),
        relative_path: path.strip_prefix(root).unwrap_or(path).to_path_buf(),
        error,
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_subfolder_is_recorded_and_the_scan_goes_on() {
        let root = std::env::temp_dir().join(format!("hypercopy-scan-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let mut scan = Scan::default();
        // A folder that cannot be listed, here because it vanished after its parent was.
        scan_subdirectory(&root, &root.join("gone"), &mut scan);
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(scan.unreadable.len(), 1);
        assert_eq!(scan.unreadable[0].relative_path, PathBuf::from("gone"));
        assert!(scan.unreadable[0].error.contains("Cannot read folder"), "{}", scan.unreadable[0].error);
    }
}
