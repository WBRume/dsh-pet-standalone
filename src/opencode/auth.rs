//! Local OpenCode 2.x pairing. Only an explicit pairing request may run the CLI.
//! The one-time link and its token never enter the settings payload or logs.
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr,
    time::Duration,
};
use windows_sys::Win32::Security::Credentials::*;

const TARGET: &str = "dsh-pet/OpenCode/local-v2";
const INVALID: &str = "请粘贴 opencode pair 生成的本机一次性链接";
const VAULT: &str = "无法访问 Windows 凭据管理器";

#[derive(Serialize, Deserialize)]
pub(super) struct Account {
    pub port: u16,
    token: String,
}

fn target() -> Vec<u16> {
    TARGET.encode_utf16().chain([0]).collect()
}

pub(super) fn forget() -> Result<(), String> {
    if unsafe { CredDeleteW(target().as_ptr(), CRED_TYPE_GENERIC, 0) } == 0
        && std::io::Error::last_os_error().raw_os_error() != Some(1168)
    {
        return Err(VAULT.into());
    }
    Ok(())
}

pub(super) fn load() -> Result<Option<Account>, String> {
    let mut raw = ptr::null_mut();
    if unsafe { CredReadW(target().as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) } == 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(1168) => Ok(None),
            _ => Err(VAULT.into()),
        };
    }
    // CredReadW owns both the structure and its blob until CredFree.
    let result = unsafe {
        let c = &*raw;
        let value = if c.CredentialBlob.is_null() {
            None
        } else {
            serde_json::from_slice::<Account>(std::slice::from_raw_parts(
                c.CredentialBlob,
                c.CredentialBlobSize as usize,
            ))
            .ok()
        };
        CredFree(raw.cast());
        value
    };
    result
        .filter(|a| a.port != 0 && !a.token.is_empty())
        .map(Some)
        .ok_or_else(|| "配对记录异常，请重新配对".into())
}

impl Account {
    pub(super) fn request(&self, method: &str, path: &str, stream: bool) -> ureq::Request {
        let basic = STANDARD.encode(format!("opencode:{}", self.token));
        let accept = if stream {
            "text/event-stream"
        } else {
            "application/json"
        };
        agent(stream)
            .request(method, &format!("http://127.0.0.1:{}{}", self.port, path))
            .set("Authorization", &format!("Basic {basic}"))
            .set("Accept", accept)
    }
    pub fn save(&self) -> Result<(), String> {
        let mut blob = serde_json::to_vec(self).map_err(|_| VAULT)?;
        let mut name = target();
        let mut user: Vec<_> = "opencode".encode_utf16().chain([0]).collect();
        let mut c: CREDENTIALW = unsafe { std::mem::zeroed() };
        c.Type = CRED_TYPE_GENERIC;
        c.TargetName = name.as_mut_ptr();
        c.UserName = user.as_mut_ptr();
        c.Persist = CRED_PERSIST_LOCAL_MACHINE;
        c.CredentialBlobSize = blob.len() as u32;
        c.CredentialBlob = blob.as_mut_ptr();
        if unsafe { CredWriteW(&c, 0) } == 0 {
            return Err(VAULT.into());
        }
        Ok(())
    }

    pub fn get(&self, path: &str, stream: bool) -> Result<ureq::Response, String> {
        let response = self.request("GET", path, stream).call();
        match response {
            Ok(r) if r.status() == 200 => Ok(r),
            Err(ureq::Error::Status(401 | 403, _)) => Err("OpenCode 授权已失效，请重新配对".into()),
            Err(ureq::Error::Transport(_)) => Err("无法连接本机 OpenCode 服务".into()),
            _ => Err("OpenCode API 不可用，请检查服务版本".into()),
        }
    }
}

fn agent(stream: bool) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(3))
        .timeout_read(Duration::from_secs(if stream { 45 } else { 8 }))
        .build()
}

fn parse_link(input: &str) -> Result<(u16, String), String> {
    let url = url::Url::parse(input.trim()).map_err(|_| INVALID)?;
    let code = url.path().strip_prefix("/auth/connect/").ok_or(INVALID)?;
    if url.scheme() != "http"
        || !matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || code.is_empty()
        || code.len() > 512
        || !code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(INVALID.into());
    }
    Ok((url.port().filter(|p| *p != 0).ok_or(INVALID)?, code.into()))
}

fn cli() -> Option<PathBuf> {
    // Prefer the CLI managed by Desktop over the legacy per-user install and any
    // older global npm shim.
    let mut paths = Vec::new();
    if let Some(roaming) = std::env::var_os("APPDATA") {
        paths.extend(desktop_clis(
            &Path::new(&roaming).join("ai.opencode.desktop/cli"),
        ));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        paths.push(
            PathBuf::from(local).join("Programs/@opencode-aidesktop/resources/opencode-cli.exe"),
        );
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path).filter(|p| p.is_absolute()) {
            paths.push(dir.join("opencode.exe"));
            paths.push(dir.join("node_modules/@opencode/cli/bin/opencode.exe"));
        }
    }
    paths.into_iter().find(|path| path.is_file())
}

/// Desktop keeps one CLI per version under
/// `<appdata>/ai.opencode.desktop/cli/<version>-<arch>/opencode-cli.exe`.
/// Return them newest first so an upgrade wins over a stale copy.
fn desktop_clis(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut found: Vec<(Vec<u64>, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| {
            (
                version_key(&entry.file_name().to_string_lossy()),
                entry.path().join("opencode-cli.exe"),
            )
        })
        .filter(|(_, exe)| exe.is_file())
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, exe)| exe).collect()
}

fn version_key(name: &str) -> Vec<u64> {
    let mut key = Vec::new();
    for part in name.split('-').next().unwrap_or_default().split('.') {
        match part.parse() {
            Ok(number) => key.push(number),
            Err(_) => return Vec::new(),
        }
    }
    key
}

fn automatic() -> Result<(u16, String), String> {
    let exe = cli().ok_or("没有找到 OpenCode CLI，请使用手动配对")?;
    let mut child = Command::new(exe)
        .arg("pair")
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| "无法启动 OpenCode CLI")?;
    let mut stdout = child.stdout.take().unwrap();
    let read = std::thread::spawn(move || {
        use std::io::Read;
        let mut output = String::new();
        let _ = stdout.by_ref().take(128 * 1024).read_to_string(&mut output);
        output
    });
    for _ in 0..200 {
        if let Ok(Some(status)) = child.try_wait() {
            if !status.success() {
                break;
            }
            let output = read.join().unwrap_or_default();
            for chunk in output.split("http://").skip(1) {
                let part = chunk
                    .split(|c: char| c.is_whitespace() || c.is_control())
                    .next()
                    .unwrap_or_default();
                if let Ok(parsed) = parse_link(&format!("http://{part}")) {
                    return Ok(parsed);
                }
            }
            return Err("未获得本机配对链接，请使用手动配对".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("OpenCode 配对命令失败或超时，请检查本机服务".into())
}

pub(super) fn redeem(link: Option<&str>) -> Result<Account, String> {
    let (port, code) = match link {
        Some(link) => parse_link(link)?,
        None => automatic()?,
    };
    let response = agent(false)
        .get(&format!("http://127.0.0.1:{port}/auth/connect/{code}"))
        .set("Accept", "application/json")
        .call()
        .map_err(|_| "配对失败，请检查链接是否已使用或过期")?;
    if response.status() != 200 {
        return Err("配对服务返回了无效响应".into());
    }
    let data: serde_json::Value = response.into_json().map_err(|_| "无法识别配对响应")?;
    let token = data["token"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() < 2048)
        .ok_or("配对响应缺少令牌")?;
    Ok(Account {
        port,
        token: token.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_cli_versions_newest_first() {
        assert!(version_key("2.5.1-x64") > version_key("2.4.9-x64"));
        assert!(version_key("2.10.0-x64") > version_key("2.9.3-arm64"));
        assert!(version_key("cache").is_empty());

        let root = std::env::temp_dir().join(format!("dsh-pet-cli-test-{}", std::process::id()));
        for dir in ["2.4.9-x64", "2.5.1-x64", "nightly"] {
            let path = root.join(dir);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("opencode-cli.exe"), b"").unwrap();
        }
        let found = desktop_clis(&root);
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(found.len(), 3);
        assert!(found[0].ends_with("2.5.1-x64/opencode-cli.exe"));
        assert!(found[1].ends_with("2.4.9-x64/opencode-cli.exe"));
        assert!(found[2].ends_with("nightly/opencode-cli.exe"));
    }
    #[test]
    fn loopback_pairing_only() {
        assert_eq!(
            parse_link("http://127.0.0.1:9099/auth/connect/a-b_2")
                .unwrap()
                .0,
            9099
        );
        for u in [
            "https://example.org:443/auth/connect/abc",
            "http://127.0.0.1:9099/auth/connect/",
            "http://localhost:80/api",
            "http://localhost:4000/auth/connect/a?redirect=x",
            "http://localhost:9099/auth/connect/a/b",
            "http://localhost:9099@evil.org/auth/connect/abc",
        ] {
            assert!(parse_link(u).is_err());
        }
    }
}
