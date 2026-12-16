use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use url::Url;

use crate::app::paths::AppPaths;
use crate::error::NuntioError;
use crate::transport::ResponseHeader;

/// A single cookie persisted in Netscape cookie-jar format (compatible with curl & nuntio.nvim).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCookie {
    pub domain: String,
    pub include_subdomains: bool,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    /// Unix epoch seconds (`0` = session cookie).
    pub expires: i64,
    pub name: String,
    pub value: String,
}

impl StoredCookie {
    pub fn is_expired(&self, now_unix: i64) -> bool {
        self.expires > 0 && self.expires <= now_unix
    }

    pub fn formatted_expiry(&self) -> String {
        if self.expires <= 0 {
            "session".to_string()
        } else if let Some(dt) = chrono::DateTime::from_timestamp(self.expires, 0) {
            dt.format("%Y-%m-%d").to_string()
        } else {
            self.expires.to_string()
        }
    }
}

/// Netscape-format cookie jar with RFC 6265 matching and `Set-Cookie` persistence.
#[derive(Debug, Clone, Default)]
pub struct CookieJar {
    pub cookies: Vec<StoredCookie>,
}

/// Legacy global cookie jar path from pre-2.0 versions.
/// Never auto-distributed across workspaces; isolated as legacy data for explicit user review.
pub fn default_cookie_jar_path(paths: &AppPaths) -> PathBuf {
    paths.data_dir.join("nuntio_cookies.jar")
}

/// Workspace- and environment-isolated persistent cookie jar path.
/// Uses fixed-length SHA-256 hex prefixes so arbitrary workspace/environment names
/// cannot escape `paths.cookies_dir()` or collide across contexts.
pub fn isolated_cookie_jar_path(paths: &AppPaths, workspace_id: &str, env_name: &str) -> PathBuf {
    let env_hash = short_scope_hash(&env_name.trim().to_ascii_lowercase());
    workspace_cookie_dir(paths, workspace_id).join(format!("{env_hash}.jar"))
}

/// Folder holding one workspace's cookie jars, one per environment.
pub fn workspace_cookie_dir(paths: &AppPaths, workspace_id: &str) -> PathBuf {
    paths.cookies_dir().join(short_scope_hash(workspace_id))
}

fn short_scope_hash(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

impl CookieJar {
    pub fn new() -> Self {
        Self {
            cookies: Vec::new(),
        }
    }

    /// Load a Netscape cookie file from disk. Missing files return an empty jar.
    pub fn load(path: &Path) -> Result<Self, NuntioError> {
        if !path.exists() {
            return Ok(Self::new());
        }
        let content = fs::read_to_string(path).map_err(|e| NuntioError::Io {
            path: path.to_path_buf(),
            message: format!("failed to read cookie jar: {e}"),
        })?;
        Ok(Self::parse_netscape(&content))
    }

    /// Parse Netscape cookie file text (supports `#HttpOnly_` domain prefix used by curl).
    pub fn parse_netscape(content: &str) -> Self {
        let mut jar = Self::new();
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let (http_only, body) = if let Some(rest) = line.strip_prefix("#HttpOnly_") {
                (true, rest)
            } else if line.starts_with('#') {
                continue;
            } else {
                (false, line)
            };

            let parts: Vec<&str> = body.split('\t').collect();
            if parts.len() < 7 {
                continue;
            }
            let domain = parts[0].trim().to_ascii_lowercase();
            let include_subdomains = parts[1].eq_ignore_ascii_case("TRUE");
            let path = parts[2].trim().to_string();
            let secure = parts[3].eq_ignore_ascii_case("TRUE");
            let expires = parts[4].trim().parse::<i64>().unwrap_or(0);
            let name = parts[5].to_string();
            let value = parts[6..].join("\t");
            if domain.is_empty() || name.is_empty() {
                continue;
            }
            jar.upsert(StoredCookie {
                domain,
                include_subdomains,
                path: if path.is_empty() {
                    "/".to_string()
                } else {
                    path
                },
                secure,
                http_only,
                expires,
                name,
                value,
            });
        }
        jar
    }

    /// Serialize to standard Netscape HTTP Cookie File format (curl-compatible).
    pub fn to_netscape_string(&self) -> String {
        let mut out = String::from(
            "# Netscape HTTP Cookie File\n# https://curl.se/docs/http-cookies.html\n# Managed by Nuntio\n\n",
        );
        for c in &self.cookies {
            let domain_col = if c.http_only {
                format!("#HttpOnly_{}", c.domain)
            } else {
                c.domain.clone()
            };
            let inc = if c.include_subdomains {
                "TRUE"
            } else {
                "FALSE"
            };
            let sec = if c.secure { "TRUE" } else { "FALSE" };
            out.push_str(&format!(
                "{domain_col}\t{inc}\t{}\t{sec}\t{}\t{}\t{}\n",
                c.path, c.expires, c.name, c.value
            ));
        }
        out
    }

    /// Persist the cookie jar to disk with owner-only permissions (`0o600` on Unix).
    pub fn save(&self, path: &Path) -> Result<(), NuntioError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| NuntioError::Io {
                path: parent.to_path_buf(),
                message: format!("failed to create cookie jar directory: {e}"),
            })?;
        }
        let body = self.to_netscape_string();
        let tmp = path.with_extension("jar.tmp");
        fs::write(&tmp, &body).map_err(|e| NuntioError::Io {
            path: tmp.clone(),
            message: format!("failed to write cookie jar: {e}"),
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&tmp, path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            NuntioError::Io {
                path: path.to_path_buf(),
                message: format!("failed to finalize cookie jar file: {e}"),
            }
        })?;
        Ok(())
    }

    pub fn upsert(&mut self, cookie: StoredCookie) {
        if let Some(existing) = self.cookies.iter_mut().find(|c| {
            c.name == cookie.name
                && c.domain.eq_ignore_ascii_case(&cookie.domain)
                && c.path == cookie.path
        }) {
            *existing = cookie;
        } else {
            self.cookies.push(cookie);
        }
    }

    pub fn remove_at(&mut self, idx: usize) -> Option<StoredCookie> {
        if idx < self.cookies.len() {
            Some(self.cookies.remove(idx))
        } else {
            None
        }
    }

    pub fn clear(&mut self) {
        self.cookies.clear();
    }

    /// Build a `Cookie` request header value for all non-expired matching cookies.
    pub fn matching_cookie_header(&self, raw_url: &str) -> Option<String> {
        self.matching_cookie_header_at(raw_url, current_unix_secs())
    }

    pub fn matching_cookie_header_at(&self, raw_url: &str, now_unix: i64) -> Option<String> {
        let parsed = Url::parse(raw_url).ok()?;
        let host = parsed.host_str()?.to_ascii_lowercase();
        let path = parsed.path();
        let is_https = parsed.scheme().eq_ignore_ascii_case("https");

        let mut matched: Vec<&StoredCookie> = self
            .cookies
            .iter()
            .filter(|c| {
                if c.is_expired(now_unix) {
                    return false;
                }
                if c.secure && !is_https {
                    return false;
                }
                domain_matches(&host, &c.domain, c.include_subdomains)
                    && path_matches(path, &c.path)
            })
            .collect();

        if matched.is_empty() {
            return None;
        }
        // RFC 6265 §5.4: longer paths precede shorter paths
        matched.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        let joined = matched
            .into_iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ");
        Some(joined)
    }

    /// Parse all `Set-Cookie` headers from a response and update/remove entries in this jar.
    /// Returns the number of cookie updates applied.
    pub fn apply_response_headers(
        &mut self,
        request_url: &str,
        headers: &[ResponseHeader],
    ) -> usize {
        self.apply_response_headers_at(request_url, headers, current_unix_secs())
    }

    pub fn apply_response_headers_at(
        &mut self,
        request_url: &str,
        headers: &[ResponseHeader],
        now_unix: i64,
    ) -> usize {
        let Ok(parsed_url) = Url::parse(request_url) else {
            return 0;
        };
        let Some(req_host) = parsed_url.host_str().map(str::to_ascii_lowercase) else {
            return 0;
        };
        let default_path = default_cookie_path(parsed_url.path());

        let mut applied = 0usize;
        for hdr in headers {
            if !hdr.name.eq_ignore_ascii_case("set-cookie") {
                continue;
            }
            let raw = String::from_utf8_lossy(&hdr.value);
            if let Some((cookie, delete)) =
                parse_set_cookie(&raw, &req_host, &default_path, now_unix)
            {
                if delete || cookie.is_expired(now_unix) {
                    self.cookies.retain(|c| {
                        !(c.name == cookie.name
                            && c.domain.eq_ignore_ascii_case(&cookie.domain)
                            && c.path == cookie.path)
                    });
                } else {
                    self.upsert(cookie);
                }
                applied += 1;
            }
        }
        applied
    }
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn domain_matches(req_host: &str, cookie_domain: &str, include_subdomains: bool) -> bool {
    let cd = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    if req_host == cd {
        return true;
    }
    if !include_subdomains {
        return false;
    }
    req_host.ends_with(&format!(".{cd}"))
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if cookie_path.is_empty() || cookie_path == "/" {
        return true;
    }
    if req_path == cookie_path {
        return true;
    }
    if let Some(rest) = req_path.strip_prefix(cookie_path) {
        return cookie_path.ends_with('/') || rest.starts_with('/');
    }
    false
}

fn default_cookie_path(req_path: &str) -> String {
    if req_path.is_empty() || !req_path.starts_with('/') {
        return "/".to_string();
    }
    if req_path == "/" {
        return "/".to_string();
    }
    match req_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => req_path[..idx].to_string(),
    }
}

fn parse_set_cookie(
    raw: &str,
    req_host: &str,
    default_path: &str,
    now_unix: i64,
) -> Option<(StoredCookie, bool)> {
    let mut parts = raw.split(';');
    let first = parts.next()?.trim();
    let (name_raw, val_raw) = first.split_once('=')?;
    let name = name_raw.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let value = val_raw.trim().to_string();

    let mut domain = req_host.to_string();
    let mut include_subdomains = false;
    let mut path = default_path.to_string();
    let mut secure = false;
    let mut http_only = false;
    let mut expires: i64 = 0;
    let mut max_age_seen = false;
    let mut delete = false;

    for attr in parts {
        let trimmed = attr.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let k_lower = k.trim().to_ascii_lowercase();
            let v_trim = v.trim();
            match k_lower.as_str() {
                "domain" => {
                    let clean = v_trim.trim_start_matches('.').to_ascii_lowercase();
                    if !clean.is_empty() {
                        // Reject cross-domain Set-Cookie (RFC 6265 §5.3 step 6)
                        if !domain_matches(req_host, &clean, true) {
                            return None;
                        }
                        domain = clean;
                        include_subdomains = true;
                    }
                }
                "path" => {
                    if v_trim.starts_with('/') {
                        path = v_trim.to_string();
                    }
                }
                "max-age" => {
                    if let Ok(secs) = v_trim.parse::<i64>() {
                        max_age_seen = true;
                        if secs <= 0 {
                            delete = true;
                            expires = 1;
                        } else {
                            expires = now_unix.saturating_add(secs);
                        }
                    }
                }
                "expires" if !max_age_seen => {
                    if let Some(ts) = parse_http_date(v_trim) {
                        expires = ts;
                        if ts <= now_unix {
                            delete = true;
                        }
                    }
                }
                _ => {}
            }
        } else {
            match trimmed.to_ascii_lowercase().as_str() {
                "secure" => secure = true,
                "httponly" => http_only = true,
                _ => {}
            }
        }
    }

    Some((
        StoredCookie {
            domain,
            include_subdomains,
            path,
            secure,
            http_only,
            expires,
            name,
            value,
        },
        delete,
    ))
}

fn parse_http_date(raw: &str) -> Option<i64> {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(raw) {
        return Some(dt.timestamp());
    }
    // Handle RFC 850 / GMT formats like "Wed, 21 Oct 2026 07:28:00 GMT" or dashes "21-Oct-2026"
    let normalized = raw.replace(" GMT", " +0000").replace(" UTC", " +0000");
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(&normalized) {
        return Some(dt.timestamp());
    }
    for fmt in [
        "%a, %d-%b-%Y %H:%M:%S %z",
        "%a, %d %b %Y %H:%M:%S %z",
        "%A, %d-%b-%y %H:%M:%S %z",
    ] {
        if let Ok(dt) = chrono::DateTime::parse_from_str(&normalized, fmt) {
            return Some(dt.timestamp());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_netscape_cookies_and_matches_requests() {
        let mut jar = CookieJar::new();
        let headers = vec![
            ResponseHeader::text(
                "set-cookie",
                b"session_id=abc123; Path=/api; HttpOnly; Secure; Max-Age=3600".to_vec(),
            ),
            ResponseHeader::text(
                "set-cookie",
                b"theme=dark; Domain=.example.com; Path=/".to_vec(),
            ),
        ];
        assert_eq!(
            jar.apply_response_headers_at(
                "https://api.example.com/api/login",
                &headers,
                1_700_000_000
            ),
            2
        );

        let serialized = jar.to_netscape_string();
        assert!(serialized.contains("#HttpOnly_api.example.com"));
        let reloaded = CookieJar::parse_netscape(&serialized);
        assert_eq!(reloaded.cookies.len(), 2);

        // HTTPS matching /api includes both (longest path first)
        let hdr = reloaded
            .matching_cookie_header_at("https://api.example.com/api/me", 1_700_000_100)
            .unwrap();
        assert_eq!(hdr, "session_id=abc123; theme=dark");

        // Plain HTTP omits Secure cookie
        let http_hdr = reloaded
            .matching_cookie_header_at("http://api.example.com/api/me", 1_700_000_100)
            .unwrap();
        assert_eq!(http_hdr, "theme=dark");

        // Subdomain matches Domain=.example.com cookie
        let sub_hdr = reloaded
            .matching_cookie_header_at("https://shop.example.com/", 1_700_000_100)
            .unwrap();
        assert_eq!(sub_hdr, "theme=dark");
    }

    #[test]
    fn rejects_cross_domain_set_cookie_and_honors_max_age_zero_delete() {
        let mut jar = CookieJar::new();
        let evil = vec![ResponseHeader::text(
            "set-cookie",
            b"hijack=1; Domain=other.com".to_vec(),
        )];
        assert_eq!(
            jar.apply_response_headers_at("https://api.example.com/", &evil, 1_700_000_000),
            0
        );
        assert!(jar.cookies.is_empty());

        jar.apply_response_headers_at(
            "https://api.example.com/",
            &[ResponseHeader::text(
                "set-cookie",
                b"tok=live; Path=/".to_vec(),
            )],
            1_700_000_000,
        );
        assert_eq!(jar.cookies.len(), 1);
        jar.apply_response_headers_at(
            "https://api.example.com/",
            &[ResponseHeader::text(
                "set-cookie",
                b"tok=; Path=/; Max-Age=0".to_vec(),
            )],
            1_700_000_010,
        );
        assert!(jar.cookies.is_empty());
    }

    #[test]
    fn isolates_cookie_jar_paths_by_workspace_and_environment() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());

        let ws1_dev = isolated_cookie_jar_path(&paths, "personal:personal", "dev");
        let ws1_prod = isolated_cookie_jar_path(&paths, "personal:personal", "production");
        let ws2_dev = isolated_cookie_jar_path(&paths, "project-uuid-2", "dev");
        let traversal = isolated_cookie_jar_path(&paths, "../../etc", "../passwd");

        assert_ne!(ws1_dev, ws1_prod);
        assert_ne!(ws1_dev, ws2_dev);
        assert!(ws1_dev.starts_with(paths.cookies_dir()));
        assert!(traversal.starts_with(paths.cookies_dir()));
        assert!(!traversal.to_string_lossy().contains(".."));
    }
}
