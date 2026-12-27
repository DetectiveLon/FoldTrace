//! Read-only NTFS change journal (USN) scanner.
//!
//! The journal already contains a compact history of file changes on the drive,
//! so FoldTrace never walks the whole file system. It reads only the journal,
//! keeps one entry per file ID, then asks Windows for the current size of each
//! file that still exists.

use std::collections::HashMap;
use std::ffi::{c_void, OsStr};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::time::Instant;

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetFileSizeEx, GetFinalPathNameByHandleW,
    GetLogicalDriveStringsW, GetVolumeInformationW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const FSCTL_QUERY_USN_JOURNAL: u32 = 0x0009_00F4;
const FSCTL_READ_USN_JOURNAL: u32 = 0x0009_00BB;

const GENERIC_READ: u32 = 0x8000_0000;
const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const FILE_SHARE_DELETE: u32 = 0x0000_0004;
const OPEN_EXISTING: u32 = 3;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;

const READ_BUFFER_BYTES: usize = 1024 * 1024;

const R_DATA_OVERWRITE: u32 = 0x0000_0001;
const R_DATA_EXTEND: u32 = 0x0000_0002;
const R_DATA_TRUNCATION: u32 = 0x0000_0004;
const R_NAMED_DATA_OVERWRITE: u32 = 0x0000_0010;
const R_NAMED_DATA_EXTEND: u32 = 0x0000_0020;
const R_NAMED_DATA_TRUNCATION: u32 = 0x0000_0040;
const R_FILE_CREATE: u32 = 0x0000_0100;
const R_FILE_DELETE: u32 = 0x0000_0200;
const R_RENAME_NEW_NAME: u32 = 0x0000_2000;
const R_HARD_LINK_CHANGE: u32 = 0x0001_0000;
const R_COMPRESSION_CHANGE: u32 = 0x0002_0000;
const R_REPARSE_POINT_CHANGE: u32 = 0x0010_0000;
const R_STREAM_CHANGE: u32 = 0x0020_0000;

/// Reasons that can change how much space a file holds.
const RELEVANT_REASONS: u32 = R_DATA_OVERWRITE
    | R_DATA_EXTEND
    | R_DATA_TRUNCATION
    | R_NAMED_DATA_OVERWRITE
    | R_NAMED_DATA_EXTEND
    | R_NAMED_DATA_TRUNCATION
    | R_FILE_CREATE
    | R_FILE_DELETE
    | R_RENAME_NEW_NAME
    | R_HARD_LINK_CHANGE
    | R_COMPRESSION_CHANGE
    | R_REPARSE_POINT_CHANGE
    | R_STREAM_CHANGE;

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
const FILETIME_UNIX_EPOCH_MS: i64 = 11_644_473_600_000;
const ERROR_ACCESS_DENIED: u32 = 5;
const ERROR_JOURNAL_NOT_ACTIVE: u32 = 1179;
const ERROR_JOURNAL_ENTRY_DELETED: u32 = 1181;

#[derive(Clone, Debug)]
pub struct DriveInfo {
    /// Example: `C:`
    pub letter: String,
    pub label: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Created,
    Grew,
    Rewritten,
    Shrunk,
    Moved,
    Linked,
    Changed,
}

impl ChangeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Created => "Created",
            Self::Grew => "Grew",
            Self::Rewritten => "Rewritten",
            Self::Shrunk => "Shrank",
            Self::Moved => "Moved",
            Self::Linked => "Linked",
            Self::Changed => "Changed",
        }
    }
}

#[derive(Clone, Debug)]
pub struct FileChange {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub changed_ms: i64,
    pub kind: ChangeKind,
}

/// Space in one folder (parent directory) touched during the period.
#[derive(Clone, Debug)]
pub struct FolderSummary {
    pub folder: String,
    /// Current size of files created inside the period (best sign of new space).
    pub new_bytes: u64,
    pub new_files: u64,
    /// Current size of existing files that grew inside the period.
    pub grown_bytes: u64,
    /// Current size of every changed file in this folder.
    pub total_bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug)]
pub struct ScanResult {
    pub start_ms: i64,
    pub end_ms: i64,
    pub total_bytes: u64,
    pub files: Vec<FileChange>,
    /// Current size of files created inside the period.
    pub new_bytes: u64,
    pub new_files: u64,
    /// Current size of existing files that got bigger inside the period.
    pub grown_bytes: u64,
    pub grown_files: u64,
    /// Current size of other changed files (rewritten, moved, smaller).
    pub other_bytes: u64,
    pub other_files: u64,
    /// Folders sorted by new space, then by total changed size.
    pub folders: Vec<FolderSummary>,
    /// Paths of files that were deleted, or no longer exist, during the period.
    pub deleted: Vec<String>,
    /// Number of deleted or missing entries.
    pub gone_count: u64,
    /// Changed files that Windows would not let us open (protected or locked).
    pub unreadable_count: u64,
    /// Timestamp of the oldest record still kept by the journal.
    pub journal_first_ms: Option<i64>,
    /// True when the requested period starts before the journal's oldest record.
    pub partial: bool,
    pub records_read: u64,
    pub duration_ms: u128,
}

#[derive(Clone, Debug)]
pub struct ScanError {
    pub message: String,
}

impl std::fmt::Display for ScanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[repr(C)]
struct UsnJournalDataV0 {
    journal_id: u64,
    first_usn: i64,
    next_usn: i64,
    lowest_valid_usn: i64,
    max_usn: i64,
    maximum_size: u64,
    allocation_delta: u64,
}

#[repr(C)]
struct ReadUsnJournalDataV0 {
    start_usn: i64,
    reason_mask: u32,
    return_only_on_close: u32,
    timeout: u64,
    bytes_to_wait_for: u64,
    journal_id: u64,
}

/// FILE_ID_DESCRIPTOR with a 64-bit NTFS file reference number.
#[repr(C)]
struct FileIdDescriptor {
    size: u32,
    kind: u32,
    file_id: i64,
    padding: [u64; 2],
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenFileById(
        volume: HANDLE,
        file_id: *const FileIdDescriptor,
        desired_access: u32,
        share_mode: u32,
        security_attributes: *const c_void,
        flags_and_attributes: u32,
        template_file: HANDLE,
    ) -> HANDLE;
}

#[link(name = "shell32")]
extern "system" {
    fn IsUserAnAdmin() -> i32;
}

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain(Some(0)).collect()
}

fn last_error_code() -> u32 {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(0) as u32
}

fn scan_error(context: &str, code: u32) -> ScanError {
    let detail = std::io::Error::from_raw_os_error(code as i32);
    let message = match code {
        ERROR_ACCESS_DENIED => format!(
            "{context}: access denied. FoldTrace needs administrator rights to read the NTFS journal."
        ),
        ERROR_JOURNAL_NOT_ACTIVE => format!(
            "{context}: the NTFS change journal is not active on this drive. Windows starts it after the first change, or an administrator can enable it with: fsutil usn createjournal m=33554432 a=8388608 C:"
        ),
        ERROR_JOURNAL_ENTRY_DELETED => format!(
            "{context}: the journal was overwritten while reading. Try again, or choose a shorter period."
        ),
        _ => format!("{context}: {detail} (Windows error {code})"),
    };
    ScanError { message }
}

fn filetime_to_unix_ms(filetime: i64) -> i64 {
    filetime / 10_000 - FILETIME_UNIX_EPOCH_MS
}

fn unix_ms_to_filetime(unix_ms: i64) -> i64 {
    unix_ms.saturating_add(FILETIME_UNIX_EPOCH_MS).saturating_mul(10_000)
}

fn read_u16(buf: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([buf[offset], buf[offset + 1]])
}

fn read_u32(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([buf[offset], buf[offset + 1], buf[offset + 2], buf[offset + 3]])
}

fn read_u64(buf: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
        buf[offset + 4],
        buf[offset + 5],
        buf[offset + 6],
        buf[offset + 7],
    ])
}

fn read_i64(buf: &[u8], offset: usize) -> i64 {
    read_u64(buf, offset) as i64
}

/// Returns true when the current process has administrator rights.
pub fn is_elevated() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}

/// Starts a new elevated copy of FoldTrace. Returns true when Windows accepted it.
pub fn relaunch_elevated() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let verb = wide("runas");
    let exe_wide = wide(&exe.to_string_lossy());
    let params = wide("--elevated-attempt");
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            verb.as_ptr(),
            exe_wide.as_ptr(),
            params.as_ptr(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    result as isize > 32
}

/// Lists local NTFS drives that can have a USN change journal.
pub fn list_ntfs_drives() -> Vec<DriveInfo> {
    let mut buffer = vec![0u16; 512];
    let length = unsafe { GetLogicalDriveStringsW(buffer.len() as u32, buffer.as_mut_ptr()) };
    if length == 0 {
        return Vec::new();
    }

    let mut roots = Vec::new();
    let mut start = 0usize;
    for index in 0..length as usize {
        if buffer[index] == 0 {
            if index > start {
                roots.push(String::from_utf16_lossy(&buffer[start..index]));
            }
            start = index + 1;
        }
    }

    let mut drives = Vec::new();
    for root in roots {
        let root_wide = wide(&root);
        let drive_type = unsafe { GetDriveTypeW(root_wide.as_ptr()) };
        if drive_type != DRIVE_FIXED && drive_type != DRIVE_REMOVABLE {
            continue;
        }

        let mut label_buffer = [0u16; 261];
        let mut fs_buffer = [0u16; 32];
        let ok = unsafe {
            GetVolumeInformationW(
                root_wide.as_ptr(),
                label_buffer.as_mut_ptr(),
                label_buffer.len() as u32,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                fs_buffer.as_mut_ptr(),
                fs_buffer.len() as u32,
            )
        };
        if ok == 0 {
            continue;
        }

        let fs_len = fs_buffer.iter().position(|&c| c == 0).unwrap_or(fs_buffer.len());
        let filesystem = String::from_utf16_lossy(&fs_buffer[..fs_len]);
        if !filesystem.eq_ignore_ascii_case("NTFS") {
            continue;
        }

        let label_len = label_buffer.iter().position(|&c| c == 0).unwrap_or(label_buffer.len());
        let label = String::from_utf16_lossy(&label_buffer[..label_len])
            .trim()
            .to_string();

        let mut free_for_caller = 0u64;
        let mut total = 0u64;
        let mut total_free = 0u64;
        let space_ok = unsafe {
            GetDiskFreeSpaceExW(
                root_wide.as_ptr(),
                &mut free_for_caller,
                &mut total,
                &mut total_free,
            )
        };
        if space_ok == 0 {
            continue;
        }

        let letter = root.trim_end_matches('\\').to_string();
        drives.push(DriveInfo {
            letter,
            label,
            total_bytes: total,
            free_bytes: total_free,
        });
    }

    drives.sort_by(|a, b| a.letter.cmp(&b.letter));
    drives
}

fn open_volume(drive: &DriveInfo) -> Result<HANDLE, ScanError> {
    let volume_path = wide(&format!("\\\\.\\{}", drive.letter));
    let handle = unsafe {
        CreateFileW(
            volume_path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            0,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        let code = last_error_code();
        return Err(scan_error(
            &format!("Cannot open volume {}", drive.letter),
            if code == 0 { ERROR_ACCESS_DENIED } else { code },
        ));
    }
    Ok(handle)
}

fn query_journal(volume: HANDLE) -> Result<UsnJournalDataV0, ScanError> {
    let mut data = UsnJournalDataV0 {
        journal_id: 0,
        first_usn: 0,
        next_usn: 0,
        lowest_valid_usn: 0,
        max_usn: 0,
        maximum_size: 0,
        allocation_delta: 0,
    };
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            volume,
            FSCTL_QUERY_USN_JOURNAL,
            ptr::null(),
            0,
            &mut data as *mut UsnJournalDataV0 as *mut c_void,
            size_of::<UsnJournalDataV0>() as u32,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        let code = last_error_code();
        return Err(scan_error("Cannot query the NTFS change journal", code));
    }
    if data.first_usn < 0 || data.next_usn < data.first_usn {
        return Err(ScanError {
            message: "The NTFS change journal returned an invalid range.".to_string(),
        });
    }
    Ok(data)
}

/// Reads the first record of the journal just to learn how far back history goes.
fn read_oldest_record_time(volume: HANDLE, journal: &UsnJournalDataV0) -> Result<Option<i64>, ScanError> {
    if journal.first_usn >= journal.next_usn {
        return Ok(None);
    }
    let request = ReadUsnJournalDataV0 {
        start_usn: journal.first_usn,
        reason_mask: u32::MAX,
        return_only_on_close: 0,
        timeout: 0,
        bytes_to_wait_for: 0,
        journal_id: journal.journal_id,
    };
    let mut buffer = vec![0u8; 64 * 1024];
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            volume,
            FSCTL_READ_USN_JOURNAL,
            &request as *const ReadUsnJournalDataV0 as *const c_void,
            size_of::<ReadUsnJournalDataV0>() as u32,
            buffer.as_mut_ptr() as *mut c_void,
            buffer.len() as u32,
            &mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        let code = last_error_code();
        if code == ERROR_JOURNAL_ENTRY_DELETED || code == ERROR_JOURNAL_NOT_ACTIVE {
            return Ok(None);
        }
        return Err(scan_error("Cannot read the NTFS change journal", code));
    }
    let returned = returned as usize;
    if returned < 8 + 60 {
        return Ok(None);
    }
    let record_length = read_u32(&buffer, 8) as usize;
    if record_length < 60 || 8 + record_length > returned {
        return Ok(None);
    }
    let major_version = read_u16(&buffer, 8 + 4);
    match major_version {
        2 => Ok(Some(filetime_to_unix_ms(read_i64(&buffer, 8 + 32)))),
        3 if record_length >= 76 => Ok(Some(filetime_to_unix_ms(read_i64(&buffer, 8 + 48)))),
        _ => Ok(None),
    }
}

fn clean_path(path: String) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path
    }
}

enum Lookup {
    Found { path: String, size: u64 },
    Gone,
    Unreadable,
}

fn lookup_file(volume: HANDLE, frn: u64) -> Lookup {
    let descriptor = FileIdDescriptor {
        size: size_of::<FileIdDescriptor>() as u32,
        kind: 0, // FileIdType
        file_id: frn as i64,
        padding: [0; 2],
    };
    let handle = unsafe {
        OpenFileById(
            volume,
            &descriptor,
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            FILE_FLAG_BACKUP_SEMANTICS,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        let code = last_error_code();
        // A stale file ID can fail as "not found" or "invalid parameter".
        return if matches!(code, 2 | 3 | 87 | 1006 | 1168) {
            Lookup::Gone
        } else {
            Lookup::Unreadable
        };
    }

    let mut path_buffer = vec![0u16; 1024];
    let mut path_len = unsafe {
        GetFinalPathNameByHandleW(
            handle,
            path_buffer.as_mut_ptr(),
            path_buffer.len() as u32,
            0,
        )
    } as usize;
    if path_len == 0 {
        unsafe {
            CloseHandle(handle);
        }
        return Lookup::Unreadable;
    }
    if path_len >= path_buffer.len() {
        path_buffer.resize(path_len + 1, 0);
        path_len = unsafe {
            GetFinalPathNameByHandleW(
                handle,
                path_buffer.as_mut_ptr(),
                path_buffer.len() as u32,
                0,
            )
        } as usize;
        if path_len == 0 || path_len >= path_buffer.len() {
            unsafe {
                CloseHandle(handle);
            }
            return Lookup::Unreadable;
        }
    }
    let path = clean_path(String::from_utf16_lossy(&path_buffer[..path_len]));

    let mut size = 0i64;
    let size_ok = unsafe { GetFileSizeEx(handle, &mut size) };
    unsafe {
        CloseHandle(handle);
    }
    if size_ok == 0 || size < 0 {
        return Lookup::Unreadable;
    }

    Lookup::Found {
        path,
        size: size as u64,
    }
}

fn classify(reasons: u32) -> ChangeKind {
    if reasons & R_FILE_CREATE != 0 {
        ChangeKind::Created
    } else if reasons & (R_DATA_EXTEND | R_NAMED_DATA_EXTEND) != 0 {
        ChangeKind::Grew
    } else if reasons & (R_DATA_OVERWRITE | R_NAMED_DATA_OVERWRITE | R_STREAM_CHANGE) != 0 {
        ChangeKind::Rewritten
    } else if reasons & (R_DATA_TRUNCATION | R_NAMED_DATA_TRUNCATION) != 0 {
        ChangeKind::Shrunk
    } else if reasons & R_RENAME_NEW_NAME != 0 {
        ChangeKind::Moved
    } else if reasons & R_HARD_LINK_CHANGE != 0 {
        ChangeKind::Linked
    } else {
        ChangeKind::Changed
    }
}

#[derive(Default)]
struct Agg {
    latest_ft: i64,
    latest_reason: u32,
    reasons: u32,
    /// Last file name seen in the journal. Used for files that no longer exist.
    name: String,
    parent_frn: u64,
    attrs: u32,
}

fn record_name(
    buf: &[u8],
    record_offset: usize,
    record_length: usize,
    len_pos: usize,
    off_pos: usize,
) -> String {
    let name_len = read_u16(buf, record_offset + len_pos) as usize;
    let name_off = read_u16(buf, record_offset + off_pos) as usize;
    let start = record_offset + name_off;
    let end = start + name_len;
    if name_len == 0
        || name_len % 2 != 0
        || end > record_offset + record_length
        || end > buf.len()
    {
        return String::new();
    }
    let units: Vec<u16> = (start..end)
        .step_by(2)
        .map(|pos| u16::from_le_bytes([buf[pos], buf[pos + 1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn kind_rank(kind: ChangeKind) -> u8 {
    match kind {
        ChangeKind::Created => 0,
        ChangeKind::Grew => 1,
        ChangeKind::Shrunk => 2,
        ChangeKind::Rewritten => 3,
        ChangeKind::Moved => 4,
        ChangeKind::Linked => 5,
        ChangeKind::Changed => 6,
    }
}

fn deleted_path(
    volume: HANDLE,
    cache: &mut HashMap<u64, Option<String>>,
    parent_frn: u64,
    name: &str,
) -> String {
    let parent = if let Some(cached) = cache.get(&parent_frn) {
        cached.clone()
    } else {
        let resolved = match lookup_file(volume, parent_frn) {
            Lookup::Found { path, .. } => Some(path),
            _ => None,
        };
        cache.insert(parent_frn, resolved.clone());
        resolved
    };
    if name.is_empty() {
        return parent.unwrap_or_else(|| "unknown file".to_string());
    }
    match parent {
        Some(parent) if parent.ends_with('\\') => format!("{parent}{name}"),
        Some(parent) => format!("{parent}\\{name}"),
        None => name.to_string(),
    }
}

/// Scans one drive's journal for changes in `[start_ms, end_ms]` (Unix milliseconds).
///
/// `progress` is called with `(files_checked, files_total)` while resolving sizes.
pub fn scan_drive(
    drive: &DriveInfo,
    start_ms: i64,
    end_ms: i64,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<ScanResult, ScanError> {
    let started = Instant::now();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let end_ms = end_ms.min(now_ms);
    if start_ms >= end_ms {
        return Err(ScanError {
            message: "The start of the period must be earlier than the end.".to_string(),
        });
    }

    let volume = open_volume(drive)?;
    let result = (|| -> Result<ScanResult, ScanError> {
        let journal = query_journal(volume)?;
        let journal_first_ms = read_oldest_record_time(volume, &journal)?;
        let partial = journal_first_ms.is_some_and(|first| start_ms < first);
        let start_ft = unix_ms_to_filetime(start_ms);
        let end_ft = unix_ms_to_filetime(end_ms);

        let mut changes: HashMap<u64, Agg> = HashMap::new();
        let mut records_read = 0u64;
        let mut start_usn = journal.first_usn;
        let mut buffer = vec![0u8; READ_BUFFER_BYTES];
        let mut safety_calls = 0u32;

        while start_usn < journal.next_usn {
            safety_calls += 1;
            if safety_calls > 100_000 {
                return Err(ScanError {
                    message: "Stopped after too many journal reads. The journal may be damaged.".to_string(),
                });
            }

            let request = ReadUsnJournalDataV0 {
                start_usn,
                reason_mask: RELEVANT_REASONS,
                return_only_on_close: 0,
                timeout: 0,
                bytes_to_wait_for: 0,
                journal_id: journal.journal_id,
            };
            let mut returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    volume,
                    FSCTL_READ_USN_JOURNAL,
                    &request as *const ReadUsnJournalDataV0 as *const c_void,
                    size_of::<ReadUsnJournalDataV0>() as u32,
                    buffer.as_mut_ptr() as *mut c_void,
                    buffer.len() as u32,
                    &mut returned,
                    ptr::null_mut(),
                )
            };
            if ok == 0 {
                let code = last_error_code();
                return Err(scan_error("Cannot read the NTFS change journal", code));
            }
            let returned = returned as usize;
            if returned < 8 {
                break;
            }

            let next_usn = read_i64(&buffer, 0);
            let mut offset = 8usize;
            while offset + 60 <= returned {
                let record_length = read_u32(&buffer, offset) as usize;
                if record_length < 60 || offset + record_length > returned {
                    break;
                }
                records_read += 1;

                let major_version = read_u16(&buffer, offset + 4);
                // Field positions depend on the record version.
                let (parent_pos, time_pos, reason_pos, attrs_pos, name_len_pos, name_off_pos) =
                    match major_version {
                        2 => (16, 32, 40, 52, 56, 58),
                        3 if record_length >= 76 => (24, 48, 56, 68, 72, 74),
                        _ => {
                            offset += record_length;
                            continue;
                        }
                    };
                let frn = read_u64(&buffer, offset + 8);
                let timestamp_ft = read_i64(&buffer, offset + time_pos);
                let reason = read_u32(&buffer, offset + reason_pos);
                let attrs = read_u32(&buffer, offset + attrs_pos);

                if timestamp_ft >= start_ft && timestamp_ft <= end_ft {
                    let relevant = reason & RELEVANT_REASONS;
                    if relevant != 0 && frn != 0 {
                        let entry = changes.entry(frn).or_default();
                        entry.reasons |= relevant;
                        if timestamp_ft >= entry.latest_ft || entry.name.is_empty() {
                            if timestamp_ft > entry.latest_ft {
                                entry.latest_ft = timestamp_ft;
                                entry.latest_reason = reason;
                            }
                            entry.attrs = attrs;
                            entry.parent_frn = read_u64(&buffer, offset + parent_pos);
                            entry.name = record_name(
                                &buffer,
                                offset,
                                record_length,
                                name_len_pos,
                                name_off_pos,
                            );
                        }
                    }
                }
                offset += record_length;
            }

            if next_usn <= start_usn {
                break;
            }
            start_usn = next_usn;
        }

        let total_to_check = changes.len() as u64;
        progress(0, total_to_check);

        let mut files = Vec::new();
        let mut deleted = Vec::new();
        let mut parent_cache: HashMap<u64, Option<String>> = HashMap::new();
        let mut unreadable_count = 0u64;

        for (index, (frn, agg)) in changes.into_iter().enumerate() {
            if index % 200 == 0 {
                progress(index as u64, total_to_check);
            }

            // Folder entries hold no file data.
            if agg.attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                continue;
            }
            let journal_name = agg.name.trim().to_string();

            match lookup_file(volume, frn) {
                Lookup::Gone => {
                    deleted.push(deleted_path(
                        volume,
                        &mut parent_cache,
                        agg.parent_frn,
                        &journal_name,
                    ));
                }
                Lookup::Unreadable => unreadable_count += 1,
                Lookup::Found { path, size } => {
                    if agg.latest_reason & R_FILE_DELETE != 0 {
                        deleted.push(deleted_path(
                            volume,
                            &mut parent_cache,
                            agg.parent_frn,
                            &journal_name,
                        ));
                        continue;
                    }
                    // Empty files hold no file data.
                    if size == 0 {
                        continue;
                    }
                    let kind = classify(agg.reasons);
                    let name = path
                        .rsplit('\\')
                        .next()
                        .unwrap_or(path.as_str())
                        .to_string();
                    files.push(FileChange {
                        name,
                        path,
                        size,
                        changed_ms: filetime_to_unix_ms(agg.latest_ft),
                        kind,
                    });
                }
            }
        }
        progress(total_to_check, total_to_check);

        // NTFS keeps its own deleted records under \$Extend; they are not user files.
        let extend_prefix = format!("{}\\$Extend\\", drive.letter).to_ascii_lowercase();
        deleted.retain(|path| !path.to_ascii_lowercase().starts_with(&extend_prefix));
        deleted.sort();
        deleted.dedup();
        let gone_count = deleted.len() as u64;

        // New files first, then files that grew, then the rest. Biggest first in each group.
        files.sort_by(|a, b| {
            kind_rank(a.kind)
                .cmp(&kind_rank(b.kind))
                .then_with(|| b.size.cmp(&a.size))
                .then_with(|| a.path.cmp(&b.path))
        });

        let mut new_bytes = 0u64;
        let mut new_files = 0u64;
        let mut grown_bytes = 0u64;
        let mut grown_files = 0u64;
        let mut other_bytes = 0u64;
        let mut other_files = 0u64;
        let mut folder_map: HashMap<String, FolderSummary> = HashMap::new();

        for file in &files {
            match file.kind {
                ChangeKind::Created => {
                    new_files += 1;
                    new_bytes += file.size;
                }
                ChangeKind::Grew => {
                    grown_files += 1;
                    grown_bytes += file.size;
                }
                _ => {
                    other_files += 1;
                    other_bytes += file.size;
                }
            }

            let folder = match file.path.rsplit_once('\\') {
                Some((dir, _)) if dir.len() == 2 && dir.ends_with(':') => format!("{dir}\\"),
                Some((dir, _)) => dir.to_string(),
                None => drive.letter.clone(),
            };
            let entry = folder_map
                .entry(folder.clone())
                .or_insert_with(|| FolderSummary {
                    folder,
                    new_bytes: 0,
                    new_files: 0,
                    grown_bytes: 0,
                    total_bytes: 0,
                    files: 0,
                });
            entry.files += 1;
            entry.total_bytes += file.size;
            match file.kind {
                ChangeKind::Created => {
                    entry.new_files += 1;
                    entry.new_bytes += file.size;
                }
                ChangeKind::Grew => entry.grown_bytes += file.size,
                _ => {}
            }
        }

        let mut folders: Vec<FolderSummary> = folder_map.into_values().collect();
        folders.sort_by(|a, b| {
            b.new_bytes
                .cmp(&a.new_bytes)
                .then_with(|| b.total_bytes.cmp(&a.total_bytes))
                .then_with(|| a.folder.cmp(&b.folder))
        });
        let total_bytes: u64 = files.iter().map(|file| file.size).sum();

        Ok(ScanResult {
            start_ms,
            end_ms,
            total_bytes,
            files,
            new_bytes,
            new_files,
            grown_bytes,
            grown_files,
            other_bytes,
            other_files,
            folders,
            deleted,
            gone_count,
            unreadable_count,
            journal_first_ms,
            partial,
            records_read,
            duration_ms: started.elapsed().as_millis(),
        })
    })();

    unsafe {
        CloseHandle(volume);
    }
    result
}
