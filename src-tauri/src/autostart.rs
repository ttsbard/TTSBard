//! Per-user Windows autostart management (`HKCU\...\Run`, ROADMAP-150).
//!
//! Registers and removes TTSBard under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
//! without administrator privileges, quotes executable paths that contain spaces,
//! passes `--autostart` so background startup is distinct from manual launches,
//! and reads `Explorer\StartupApproved\Run` to distinguish registration from
//! system-level disablement (Task Manager / Windows Settings) without silently
//! overriding the user's Windows choice.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Registry value name under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
/// and `StartupApproved\Run`.
pub const AUTOSTART_VALUE_NAME: &str = "TTSBard";

/// CLI flag passed to the executable when launched by Windows autostart.
pub const AUTOSTART_FLAG: &str = "--autostart";

/// Current Windows autostart state as observed in the registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartStatusDto {
    /// Whether `HKCU\...\Run\TTSBard` exists.
    pub registered: bool,
    /// Whether Windows (`StartupApproved\Run`) currently blocks the entry.
    pub blocked_by_windows: bool,
    /// Whether the registered command points to the currently running EXE.
    pub matches_current_exe: bool,
    /// Whether the registered command carries `--autostart` as a separate
    /// argument. A registered entry without the flag still launches the app,
    /// but as a manual-looking start (window shown) — reported as a mismatch.
    pub has_autostart_flag: bool,
}

/// Outcome of a registration write, always settled against a fresh registry
/// read so the caller never has to guess whether the change landed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutostartWriteOutcome {
    /// Registry state observed after the write, `None` when the verification
    /// read itself failed (the write may or may not have landed).
    pub status: Option<AutostartStatusDto>,
    /// Whether the post-write verification read succeeded.
    pub verified: bool,
    /// A disable request kept an existing `Run` entry that does not point to
    /// the current executable: deleting another copy's entry requires the
    /// user's explicit choice, so it was left untouched.
    pub foreign_entry_kept: bool,
}

/// Format the command line written into `HKCU\...\Run`.
/// Always quotes the executable path so spaces are preserved, followed by `--autostart`.
pub fn format_run_command(exe_path: &Path) -> String {
    format!("\"{}\" {}", exe_path.display(), AUTOSTART_FLAG)
}

/// Extract the executable path from a Windows `Run` command string.
/// Handles both quoted (`"C:\Path With Spaces\ttsbard.exe" --autostart`) and
/// unquoted (`C:\Path\ttsbard.exe --autostart`) values.
pub fn parse_run_executable(command: &str) -> Option<PathBuf> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end_quote = rest.find('"')?;
        let path = rest[..end_quote].trim();
        if path.is_empty() {
            return None;
        }
        return Some(PathBuf::from(path));
    }
    let first_token = trimmed.split_whitespace().next()?;
    if first_token.is_empty() {
        return None;
    }
    Some(PathBuf::from(first_token))
}

/// Whether the `Run` command carries `--autostart` as a separate argument.
///
/// Only an exact whitespace-separated argument counts: `--autostartx`,
/// `-autostart`, `--autostart=1` and a flag glued to the exe path inside the
/// quotes are all different things and must not read as the flag. A damaged
/// entry (unclosed quote, empty) has no parseable argument part at all.
pub fn run_command_has_autostart_flag(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Arguments start after the closing quote (quoted exe) or after the first
    // whitespace token (unquoted exe).
    let args_part = if let Some(rest) = trimmed.strip_prefix('"') {
        match rest.find('"') {
            Some(end_quote) => &rest[end_quote + 1..],
            // Damaged entry: the opening quote is never closed.
            None => return false,
        }
    } else {
        match trimmed.find(char::is_whitespace) {
            Some(first_gap) => &trimmed[first_gap..],
            // Single bare token: an exe path without arguments.
            None => "",
        }
    };
    args_part
        .split_whitespace()
        .any(|arg| arg == AUTOSTART_FLAG)
}

/// What a disable request should do with the existing `Run` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisablePlan {
    /// No entry: nothing to remove.
    AlreadyAbsent,
    /// The entry points to the current executable: safe to delete.
    DeleteOwnEntry,
    /// The entry points to a different executable: another copy owns it and
    /// must not be deleted without the user's explicit choice.
    KeepForeignEntry,
    /// The entry is empty or damaged (unparsable command): its ownership is
    /// unclear, so it stays and the UI offers the explicit repair action.
    KeepUnparsableEntry,
}

/// Decide what disabling autostart may do with the current `Run` value.
///
/// Only a positively identified own entry is deleted: the registered command
/// must parse and point at the running executable. Anything else (another
/// path, empty or damaged value) is left untouched.
pub fn disable_plan(run_command: Option<&str>, current_exe: &Path) -> DisablePlan {
    let Some(command) = run_command else {
        return DisablePlan::AlreadyAbsent;
    };
    let Some(registered_exe) = parse_run_executable(command) else {
        return DisablePlan::KeepUnparsableEntry;
    };
    if exe_paths_match(&registered_exe, current_exe) {
        DisablePlan::DeleteOwnEntry
    } else {
        DisablePlan::KeepForeignEntry
    }
}

/// Compare two executable paths for equality (case-insensitive on Windows).
pub fn exe_paths_match(registered: &Path, current: &Path) -> bool {
    #[cfg(windows)]
    {
        registered
            .to_string_lossy()
            .eq_ignore_ascii_case(&current.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        registered == current
    }
}

/// Interpret the `StartupApproved\Run` binary blob.
/// Windows marks an entry disabled when the first byte is odd (e.g. `0x03`, `0x01`),
/// and enabled when even (`0x02`, `0x06`, etc.) or absent.
pub fn is_startup_approved_blocked(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|first| first % 2 == 1)
}

/// True when the current process was started with the `--autostart` flag.
pub fn is_autostart_launch() -> bool {
    argv_contains_flag(std::env::args_os())
}

/// Whether one of `args` equals `--autostart` exactly. Similar arguments
/// (`--autostartx`, `--autostart=1`, `-autostart`) are not the flag.
fn argv_contains_flag<I>(args: I) -> bool
where
    I: IntoIterator,
    I::Item: AsRef<std::ffi::OsStr>,
{
    args.into_iter().any(|arg| arg.as_ref() == AUTOSTART_FLAG)
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_BINARY,
        REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
    };

    const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const STARTUP_APPROVED_SUBKEY: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn read_reg_string(subkey: &str, value_name: &str) -> Result<Option<String>, String> {
        let subkey_w = to_wide_null(subkey);
        let value_w = to_wide_null(value_name);
        let mut hkey = HKEY::default();
        let open_status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if open_status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if open_status != ERROR_SUCCESS {
            return Err(format!(
                "Failed to open registry key '{}': {:?}",
                subkey, open_status
            ));
        }
        let _guard = RegKeyGuard(hkey);

        let mut data_type = REG_VALUE_TYPE::default();
        let mut byte_len: u32 = 0;
        let query_len_status = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(value_w.as_ptr()),
                None,
                Some(&mut data_type),
                None,
                Some(&mut byte_len),
            )
        };
        if query_len_status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if query_len_status != ERROR_SUCCESS {
            return Err(format!(
                "Failed to query registry value '{}': {:?}",
                value_name, query_len_status
            ));
        }
        if byte_len == 0 {
            return Ok(Some(String::new()));
        }
        let mut buf = vec![0u8; byte_len as usize];
        let query_status = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(value_w.as_ptr()),
                None,
                Some(&mut data_type),
                Some(buf.as_mut_ptr()),
                Some(&mut byte_len),
            )
        };
        if query_status != ERROR_SUCCESS {
            return Err(format!(
                "Failed to read registry value '{}': {:?}",
                value_name, query_status
            ));
        }
        let u16_len = (byte_len as usize) / 2;
        let wide: Vec<u16> = buf
            .as_chunks::<2>()
            .0
            .iter()
            .take(u16_len)
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let trimmed = wide.split(|&c| c == 0).next().unwrap_or(&[]);
        Ok(Some(String::from_utf16_lossy(trimmed)))
    }

    fn read_reg_binary(subkey: &str, value_name: &str) -> Result<Option<Vec<u8>>, String> {
        let subkey_w = to_wide_null(subkey);
        let value_w = to_wide_null(value_name);
        let mut hkey = HKEY::default();
        let open_status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if open_status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if open_status != ERROR_SUCCESS {
            return Err(format!(
                "Failed to open registry key '{}': {:?}",
                subkey, open_status
            ));
        }
        let _guard = RegKeyGuard(hkey);

        let mut data_type = REG_VALUE_TYPE::default();
        let mut byte_len: u32 = 0;
        let query_len_status = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(value_w.as_ptr()),
                None,
                Some(&mut data_type),
                None,
                Some(&mut byte_len),
            )
        };
        if query_len_status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if query_len_status != ERROR_SUCCESS {
            return Err(format!(
                "Failed to query registry value '{}': {:?}",
                value_name, query_len_status
            ));
        }
        if byte_len == 0 || data_type != REG_BINARY {
            return Ok(None);
        }
        let mut buf = vec![0u8; byte_len as usize];
        let query_status = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(value_w.as_ptr()),
                None,
                Some(&mut data_type),
                Some(buf.as_mut_ptr()),
                Some(&mut byte_len),
            )
        };
        if query_status != ERROR_SUCCESS {
            return Err(format!(
                "Failed to read registry value '{}': {:?}",
                value_name, query_status
            ));
        }
        buf.truncate(byte_len as usize);
        Ok(Some(buf))
    }

    /// Read the raw `Run` command stored for the app value (`None` when absent).
    pub fn read_run_value() -> Result<Option<String>, String> {
        read_reg_string(RUN_SUBKEY, AUTOSTART_VALUE_NAME)
    }

    pub fn read_status(current_exe: &Path) -> Result<AutostartStatusDto, String> {
        let run_val = read_reg_string(RUN_SUBKEY, AUTOSTART_VALUE_NAME)?;
        let Some(cmd) = run_val else {
            return Ok(AutostartStatusDto {
                registered: false,
                blocked_by_windows: false,
                matches_current_exe: false,
                has_autostart_flag: false,
            });
        };
        let matches_current_exe = parse_run_executable(&cmd)
            .is_some_and(|reg_exe| exe_paths_match(&reg_exe, current_exe));
        let has_autostart_flag = run_command_has_autostart_flag(&cmd);
        // The StartupApproved state is read independently of the path check:
        // an entry with a stale path is still subject to the system block, and
        // both facts must reach the UI together.
        let blocked_by_windows = read_reg_binary(STARTUP_APPROVED_SUBKEY, AUTOSTART_VALUE_NAME)?
            .is_some_and(|bytes| is_startup_approved_blocked(&bytes));
        Ok(AutostartStatusDto {
            registered: true,
            blocked_by_windows,
            matches_current_exe,
            has_autostart_flag,
        })
    }

    pub fn set_registered(enabled: bool, current_exe: &Path) -> Result<(), String> {
        let subkey_w = to_wide_null(RUN_SUBKEY);
        let value_w = to_wide_null(AUTOSTART_VALUE_NAME);

        if enabled {
            let mut hkey = HKEY::default();
            let create_status = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(subkey_w.as_ptr()),
                    0,
                    None,
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut hkey,
                    None,
                )
            };
            if create_status != ERROR_SUCCESS {
                return Err(format!(
                    "Failed to open autostart registry key: {:?}",
                    create_status
                ));
            }
            let _guard = RegKeyGuard(hkey);

            let cmd_w = to_wide_null(&format_run_command(current_exe));
            let bytes =
                unsafe { std::slice::from_raw_parts(cmd_w.as_ptr() as *const u8, cmd_w.len() * 2) };
            let set_status =
                unsafe { RegSetValueExW(hkey, PCWSTR(value_w.as_ptr()), 0, REG_SZ, Some(bytes)) };
            if set_status != ERROR_SUCCESS {
                return Err(format!(
                    "Failed to write autostart registry value: {:?}",
                    set_status
                ));
            }
            Ok(())
        } else {
            let mut hkey = HKEY::default();
            let open_status = unsafe {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(subkey_w.as_ptr()),
                    0,
                    KEY_SET_VALUE,
                    &mut hkey,
                )
            };
            if open_status == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            if open_status != ERROR_SUCCESS {
                return Err(format!(
                    "Failed to open autostart registry key for removal: {:?}",
                    open_status
                ));
            }
            let _guard = RegKeyGuard(hkey);

            let del_status = unsafe { RegDeleteValueW(hkey, PCWSTR(value_w.as_ptr())) };
            if del_status == ERROR_FILE_NOT_FOUND || del_status == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!(
                    "Failed to delete autostart registry value: {:?}",
                    del_status
                ))
            }
        }
    }
}

/// Read the current per-user Windows autostart status.
pub fn read_autostart_status() -> Result<AutostartStatusDto, String> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()
            .map_err(|e| format!("Failed to resolve current executable: {}", e))?;
        win_impl::read_status(&exe)
    }
    #[cfg(not(windows))]
    {
        Ok(AutostartStatusDto {
            registered: false,
            blocked_by_windows: false,
            matches_current_exe: false,
        })
    }
}

/// Register or unregister the current executable in per-user Windows autostart.
///
/// The result is always settled against a fresh registry read after the write:
/// a failed verification read reports `verified: false` (indeterminate state)
/// instead of a hard error, so the caller never rolls back a change that may
/// have landed. A disable request keeps a foreign or unparsable entry instead
/// of deleting another copy's registration.
pub fn apply_autostart_registration(enabled: bool) -> Result<AutostartWriteOutcome, String> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe()
            .map_err(|e| format!("Failed to resolve current executable: {}", e))?;
        let mut foreign_entry_kept = false;
        if enabled {
            win_impl::set_registered(true, &exe)?;
        } else {
            let run_val = win_impl::read_run_value()?;
            match disable_plan(run_val.as_deref(), &exe) {
                DisablePlan::AlreadyAbsent => {}
                DisablePlan::DeleteOwnEntry => win_impl::set_registered(false, &exe)?,
                DisablePlan::KeepForeignEntry | DisablePlan::KeepUnparsableEntry => {
                    foreign_entry_kept = true;
                }
            }
        }
        match win_impl::read_status(&exe) {
            Ok(status) => Ok(AutostartWriteOutcome {
                status: Some(status),
                verified: true,
                foreign_entry_kept,
            }),
            // The write itself succeeded (or was intentionally skipped), but
            // the verification read failed: report the indeterminate state
            // instead of pretending to know the outcome.
            Err(_) => Ok(AutostartWriteOutcome {
                status: None,
                verified: false,
                foreign_entry_kept,
            }),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("Autostart is only supported on Windows".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_run_command_quotes_paths_with_spaces_and_appends_flag() {
        let path = Path::new(r"C:\Program Files\TTSBard\ttsbard.exe");
        assert_eq!(
            format_run_command(path),
            r#""C:\Program Files\TTSBard\ttsbard.exe" --autostart"#
        );
    }

    #[test]
    fn parse_run_executable_handles_quoted_unquoted_and_empty() {
        assert_eq!(
            parse_run_executable(r#""C:\Program Files\TTSBard\ttsbard.exe" --autostart"#),
            Some(PathBuf::from(r"C:\Program Files\TTSBard\ttsbard.exe"))
        );
        assert_eq!(
            parse_run_executable(r"C:\TTSBard\ttsbard.exe --autostart"),
            Some(PathBuf::from(r"C:\TTSBard\ttsbard.exe"))
        );
        assert_eq!(parse_run_executable(""), None);
        assert_eq!(parse_run_executable("   "), None);
        assert_eq!(parse_run_executable(r#""""#), None);
    }

    #[test]
    fn run_command_has_autostart_flag_requires_separate_exact_argument() {
        let exe = r"C:\TTSBard\ttsbard.exe";
        // Exact separate flag, quoted and unquoted exe.
        assert!(run_command_has_autostart_flag(&format!(
            r#""{exe}" --autostart"#
        )));
        assert!(run_command_has_autostart_flag(&format!(
            r"{exe} --autostart"
        )));
        // Missing flag.
        assert!(!run_command_has_autostart_flag(&format!(r#""{exe}""#)));
        assert!(!run_command_has_autostart_flag(exe));
        // Similar arguments must not count as the flag.
        assert!(!run_command_has_autostart_flag(&format!(
            r#""{exe}" --autostartx"#
        )));
        assert!(!run_command_has_autostart_flag(&format!(
            r#""{exe}" -autostart"#
        )));
        assert!(!run_command_has_autostart_flag(&format!(
            r#""{exe}" --autostart=1"#
        )));
        assert!(!run_command_has_autostart_flag(&format!(
            r#""{exe}" /autostart"#
        )));
        // A flag-looking substring inside the quoted path is not an argument.
        assert!(run_command_has_autostart_flag(
            r#""C:\weird--autostart\x.exe" --autostart"#
        ));
        assert!(!run_command_has_autostart_flag(
            r#""C:\weird--autostart\x.exe""#
        ));
        // Empty and damaged entries.
        assert!(!run_command_has_autostart_flag(""));
        assert!(!run_command_has_autostart_flag("   "));
        assert!(!run_command_has_autostart_flag(
            r#""unclosed quote --autostart"#
        ));
    }

    #[test]
    fn disable_plan_deletes_only_positively_owned_entries() {
        let own = Path::new(r"C:\Program Files\TTSBard\ttsbard.exe");
        assert_eq!(disable_plan(None, own), DisablePlan::AlreadyAbsent);
        // Own entry (case differences included) may be deleted.
        assert_eq!(
            disable_plan(
                Some(r#""C:\program files\ttsbard\TTSBard.exe" --autostart"#),
                own
            ),
            DisablePlan::DeleteOwnEntry
        );
        // Another copy's entry stays.
        assert_eq!(
            disable_plan(
                Some(r#""D:\Portable\TTSBard\ttsbard.exe" --autostart"#),
                own
            ),
            DisablePlan::KeepForeignEntry
        );
        // Empty and damaged entries have unclear ownership and stay.
        assert_eq!(
            disable_plan(Some(""), own),
            DisablePlan::KeepUnparsableEntry
        );
        assert_eq!(
            disable_plan(Some(r#""unclosed"#), own),
            DisablePlan::KeepUnparsableEntry
        );
    }

    #[test]
    fn argv_contains_flag_ignores_similar_arguments() {
        let flag =
            |args: &[&str]| argv_contains_flag(args.iter().map(|a| std::ffi::OsString::from(*a)));
        assert!(flag(&["app", "--autostart"]));
        assert!(!flag(&["app"]));
        assert!(!flag(&["app", "--autostartx"]));
        assert!(!flag(&["app", "--autostart=1"]));
        assert!(!flag(&["app", "-autostart"]));
    }

    #[test]
    fn exe_paths_match_detects_changed_exe_and_case_differences() {
        let a = Path::new(r"C:\Program Files\TTSBard\ttsbard.exe");
        let b = Path::new(r"c:\program files\ttsbard\TTSBard.exe");
        let c = Path::new(r"D:\Portable\TTSBard\ttsbard.exe");
        assert!(exe_paths_match(a, b));
        assert!(!exe_paths_match(a, c));
    }

    #[test]
    fn startup_approved_distinguishes_blocked_from_enabled() {
        assert!(!is_startup_approved_blocked(&[]));
        assert!(!is_startup_approved_blocked(&[0x02, 0x00, 0x00]));
        assert!(!is_startup_approved_blocked(&[0x06, 0x00, 0x00]));
        assert!(is_startup_approved_blocked(&[0x03, 0x00, 0x00]));
        assert!(is_startup_approved_blocked(&[0x01, 0x00, 0x00]));
    }

    #[test]
    fn formatted_command_round_trips_with_flag_detection() {
        let path = Path::new(r"C:\Program Files (x86)\TTSBard\ttsbard.exe");
        let command = format_run_command(path);
        assert_eq!(parse_run_executable(&command), Some(path.to_path_buf()));
        assert!(run_command_has_autostart_flag(&command));
        assert_eq!(
            disable_plan(Some(&command), path),
            DisablePlan::DeleteOwnEntry
        );
    }
}
