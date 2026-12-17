//! DSH Web 认证：把 `dsh web` 启动输出的进程令牌换成会话 Cookie。
//!
//! DSH Web 的 `/api` 通道要求浏览器会话 Cookie（`dsh-auth-…=v1.…`）。
//! 浏览器登录握手是 `GET /?token=<进程令牌>` → 303 + `Set-Cookie`；桌宠走同一
//! 握手：设置里粘贴一次令牌（或完整 URL），之后所有 HTTP/WebSocket 请求携带
//! 该 Cookie。Cookie 由 DSH 持久化密钥签名、与地址绑定，`dsh web` 重启后仍然
//! 有效；只有 Cookie 失效（401）时才用设置中的令牌重新交换。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ureq::Agent;

/// 缓存有效期远小于 DSH 默认 Cookie 生存期（30 天）；
/// 期间不重复交换，超时或 401 后重新握手。
const CACHE_TTL: Duration = Duration::from_secs(60 * 60);

#[derive(Clone)]
struct CachedCookie {
    /// 同一地址更换令牌后，不能用旧登录态验证新令牌。
    token: String,
    /// `name=value` 形式，可直接放进 `Cookie` 头。
    value: String,
    minted_at: Instant,
}

fn cache() -> &'static Mutex<HashMap<String, CachedCookie>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedCookie>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 从用户粘贴内容提取令牌：接受完整 URL（含 `?token=…`）或裸令牌。
/// 返回 `None` 表示输入为空或无法识别出令牌。
pub fn extract_token(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(at) = trimmed.find("token=") {
        let rest = &trimmed[at + "token=".len()..];
        let end = rest.find(['&', '#', ' ', '"', '\'']).unwrap_or(rest.len());
        let value = rest[..end].trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    // 裸令牌：base64url 字符集，不含空白与 URL 结构。
    if trimmed.contains(char::is_whitespace) || trimmed.contains("://") {
        return None;
    }
    Some(trimmed.to_string())
}

fn exchange_agent() -> Agent {
    ureq::builder()
        .redirects(0)
        .timeout(Duration::from_secs(5))
        .build()
}

/// 用进程令牌完成浏览器登录握手：`GET /?token=…` → 303 + `Set-Cookie`。
/// 返回可直接放进 `Cookie` 头的 `name=value`。
pub fn exchange_cookie(authority: &str, token: &str) -> Result<String, String> {
    let url = format!("http://{authority}/?token={token}");
    let response = exchange_agent()
        .get(&url)
        .set("Accept", "text/html")
        .call()
        .map_err(|error| match error {
            ureq::Error::Status(status, _) => format!(
                "令牌被 DSH 拒绝（HTTP {status}）；令牌随 dsh web 重启而更换，请重新复制 dsh web 启动输出的 URL"
            ),
            _ => "无法连接 DSH Web 进行令牌交换".to_string(),
        })?;
    if response.status() != 303 {
        return Err(format!("令牌交换返回异常状态 HTTP {}", response.status()));
    }
    response
        .all("set-cookie")
        .iter()
        .find_map(|raw| raw.split(';').next())
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "令牌交换成功但未返回会话 Cookie".to_string())
}

/// 取当前可用的 `Cookie` 头；优先使用缓存，未命中则用设置中的令牌交换。
pub fn cookie_header(authority: &str, token: Option<&str>) -> Result<String, String> {
    let token = token
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "DSH Web 已开启令牌认证：请在设置中粘贴 dsh web 启动输出的 URL（或其中 token 参数）"
                .to_string()
        })?;
    if let Some(cookie) = cached_cookie(authority, token) {
        return Ok(cookie);
    }
    let cookie = exchange_cookie(authority, token)?;
    if let Ok(mut map) = cache().lock() {
        map.insert(
            authority.to_string(),
            CachedCookie {
                token: token.to_owned(),
                value: cookie.clone(),
                minted_at: Instant::now(),
            },
        );
    }
    Ok(cookie)
}

fn cached_cookie(authority: &str, token: &str) -> Option<String> {
    let map = cache().lock().ok()?;
    let cached = map.get(authority)?;
    (cached.token == token && cached.minted_at.elapsed() < CACHE_TTL)
        .then(|| cached.value.clone())
}

/// 认证被拒（401）后丢弃缓存，下一次请求重新交换。
pub fn invalidate_cookie(authority: &str) {
    if let Ok(mut map) = cache().lock() {
        map.remove(authority);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_token_from_full_url() {
        assert_eq!(
            extract_token("dsh web: http://127.0.0.1:3080/?token=F2BYCf4JO-R46uZ8OA1W6EvFIOPJnTFbRZIhiTRAxos"),
            Some("F2BYCf4JO-R46uZ8OA1W6EvFIOPJnTFbRZIhiTRAxos".to_string())
        );
        assert_eq!(
            extract_token("http://127.0.0.1:3080/?token=abc&x=1"),
            Some("abc".to_string())
        );
    }

    #[test]
    fn extracts_bare_token_and_rejects_noise() {
        assert_eq!(
            extract_token("  F2BYCf4JO-R46uZ8OA1W6EvFIOPJnTFbRZIhiTRAxos  "),
            Some("F2BYCf4JO-R46uZ8OA1W6EvFIOPJnTFbRZIhiTRAxos".to_string())
        );
        assert_eq!(extract_token(""), None);
        assert_eq!(extract_token("   "), None);
        assert_eq!(extract_token("http://example.test/a"), None);
        assert_eq!(extract_token("两段 token"), None);
    }

    #[test]
    fn changing_or_removing_token_cannot_reuse_a_previous_login() {
        let authority = "test-token-change:3080";
        cache().lock().unwrap().insert(
            authority.into(),
            CachedCookie {
                token: "first".into(),
                value: "session=example".into(),
                minted_at: Instant::now(),
            },
        );
        assert_eq!(cached_cookie(authority, "first").as_deref(), Some("session=example"));
        assert!(cached_cookie(authority, "second").is_none());
        assert!(cookie_header(authority, None).is_err());
        invalidate_cookie(authority);
    }

    #[test]
    fn invalidation_clears_cached_cookie() {
        let authority = "test-authority:3080";
        invalidate_cookie(authority);
        assert!(cookie_header(authority, None).is_err());
        invalidate_cookie(authority);
    }
}
