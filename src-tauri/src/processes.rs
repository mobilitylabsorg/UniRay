//! The running apps for the app picker (desktop): "which app should go where".
//! A rule matches what Xray's `process` matcher reads: the process name, so one
//! entry is a name with the path of one of its executables.

use serde::Serialize;

use crate::error::{CmdError, CmdResult};

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProcessInfo {
    /// The executable's file name (`chrome.exe`).
    pub name: String,
    /// Its full path, when the system tells it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// How many processes of that name run.
    pub count: usize,
}

/// One entry per name (case-insensitive on Windows), by name, without this
/// app's own processes.
fn aggregate(items: impl IntoIterator<Item = (String, Option<String>)>, case_insensitive: bool) -> Vec<ProcessInfo> {
    let mut by_name: std::collections::HashMap<String, ProcessInfo> = std::collections::HashMap::new();
    for (name, path) in items {
        let name = name.trim().to_owned();
        let lower = name.to_lowercase();
        if name.is_empty() || lower.starts_with("uniray") || lower == "xray" || lower == "xray.exe" {
            continue;
        }
        let key = if case_insensitive { lower } else { name.clone() };
        let entry = by_name.entry(key).or_insert(ProcessInfo { name, path: None, count: 0 });
        entry.count += 1;
        if entry.path.is_none() {
            entry.path = path.filter(|path| !path.trim().is_empty());
        }
    }
    let mut list: Vec<ProcessInfo> = by_name.into_values().collect();
    list.sort_by_key(|info| info.name.to_lowercase());
    list
}

/// The output of `Get-CimInstance Win32_Process | Select Name,ExecutablePath |
/// ConvertTo-Json`: an array, or a bare object when there is one process.
fn parse_windows(json: &str) -> Result<Vec<ProcessInfo>, String> {
    let value: serde_json::Value = serde_json::from_str(json.trim().trim_start_matches('\u{feff}')).map_err(|err| err.to_string())?;
    let items = match value {
        serde_json::Value::Array(items) => items,
        object @ serde_json::Value::Object(_) => vec![object],
        _ => return Err("unexpected output".into()),
    };
    Ok(aggregate(
        items.iter().filter_map(|item| {
            let name = item.get("Name")?.as_str()?.to_owned();
            let path = item.get("ExecutablePath").and_then(|path| path.as_str()).map(str::to_owned);
            Some((name, path))
        }),
        true,
    ))
}

/// `ps -axo comm=`: macOS prints the executable's path, Linux its name.
#[cfg_attr(windows, allow(dead_code))]
fn parse_ps(text: &str) -> Vec<ProcessInfo> {
    aggregate(
        text.lines().map(str::trim).filter(|line| !line.is_empty()).map(|line| {
            let name = line.rsplit('/').next().unwrap_or(line).to_owned();
            (name, line.starts_with('/').then(|| line.to_owned()))
        }),
        false,
    )
}

#[tauri::command]
pub async fn list_processes() -> CmdResult<Vec<ProcessInfo>> {
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let mut command = tokio::process::Command::new(format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe"));
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_Process | Select-Object Name,ExecutablePath | ConvertTo-Json -Compress",
            ])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(15), command.output())
            .await
            .map_err(|_| CmdError::new("io", "listing the processes timed out"))?
            .map_err(CmdError::io)?;
        parse_windows(&String::from_utf8_lossy(&output.stdout)).map_err(|err| CmdError::new("io", err))
    }
    #[cfg(all(unix, not(target_os = "android"), not(target_os = "ios")))]
    {
        let output = tokio::process::Command::new("/bin/ps").args(["-axo", "comm="]).output().await.map_err(CmdError::io)?;
        Ok(parse_ps(&String::from_utf8_lossy(&output.stdout)))
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        Err(CmdError::new("io", "not available on this platform"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_list_is_grouped_by_name_and_skips_own_processes() {
        let json = r#"[{"Name":"chrome.exe","ExecutablePath":"C:\\Program Files\\Google\\Chrome\\chrome.exe"},
            {"Name":"Chrome.exe","ExecutablePath":null},{"Name":"System","ExecutablePath":null},
            {"Name":"uniray.exe","ExecutablePath":"C:\\u\\uniray.exe"},{"Name":"xray.exe","ExecutablePath":null}]"#;
        let list = parse_windows(json).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "chrome.exe");
        assert_eq!(list[0].count, 2);
        assert_eq!(list[0].path.as_deref(), Some(r"C:\Program Files\Google\Chrome\chrome.exe"));
        assert_eq!(list[1].name, "System");
        assert_eq!(list[1].path, None);
    }

    #[test]
    fn windows_single_process_is_an_object() {
        let list = parse_windows("\u{feff}{\"Name\":\"a.exe\",\"ExecutablePath\":\"C:\\\\a.exe\"}").unwrap();
        assert_eq!(list, vec![ProcessInfo { name: "a.exe".into(), path: Some(r"C:\a.exe".into()), count: 1 }]);
        assert!(parse_windows("nonsense").is_err());
    }

    #[test]
    fn ps_output_gives_names_and_paths() {
        let list = parse_ps("/usr/bin/curl\n/usr/bin/curl\nkworker/0:1\n\n/Applications/Safari.app/Contents/MacOS/Safari\n");
        assert_eq!(list.iter().find(|info| info.name == "curl").map(|info| info.count), Some(2));
        let safari = list.iter().find(|info| info.name == "Safari").unwrap();
        assert_eq!(safari.path.as_deref(), Some("/Applications/Safari.app/Contents/MacOS/Safari"));
    }
}
