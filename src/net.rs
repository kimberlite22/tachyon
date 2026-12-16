//! A small HTTPS GET built on WinHTTP (Windows) or curl (macOS/Linux).
//!
//! Used for the update check and for fetching an extension from the Chrome or Edge store without
//! pulling a heavy TLS/HTTP crate into Tachyon.

#[cfg_attr(not(windows), allow(dead_code))]
struct Url<'a> {
    host: &'a str,
    port: u16,
    path: String,
    secure: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn parse_url(url: &str) -> Result<Url<'_>, String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("Invalid URL format: {url}"))?;
    let secure = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        other => return Err(format!("Unsupported protocol: {other}")),
    };
    let split = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(split);
    let path = if path.is_empty() {
        "/".to_string()
    } else {
        path.to_string()
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
            (h, p.parse().unwrap_or(if secure { 443 } else { 80 }))
        }
        _ => (authority, if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(format!("URL has no hostname: {url}"));
    }
    Ok(Url {
        host,
        port,
        path,
        secure,
    })
}

pub fn get(url: &str, accept: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    imp::get(url, accept, max_bytes)
}

pub fn redirect_target(url: &str) -> Result<String, String> {
    imp::redirect_target(url)
}

#[cfg(windows)]
pub use imp::get_into;

#[cfg(windows)]
mod imp {
    use super::parse_url;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
        WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetOption, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
    };

    struct Handle(*mut core::ffi::c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    struct Response {
        request: Handle,
        _connect: Handle,
        _session: Handle,
        status: u32,
    }

    fn send(url: &str, accept: &str, follow_redirects: bool) -> Result<Response, String> {
        let parsed = parse_url(url)?;
        unsafe {
            let session = Handle(WinHttpOpen(
                &HSTRING::from("Tachyon"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ));
            if session.0.is_null() {
                return Err("Could not create WinHTTP session".into());
            }
            let connect = Handle(WinHttpConnect(
                session.0,
                &HSTRING::from(parsed.host),
                parsed.port,
                0,
            ));
            if connect.0.is_null() {
                return Err(format!("Could not connect to {}", parsed.host));
            }
            let flags = if parsed.secure {
                WINHTTP_FLAG_SECURE
            } else {
                Default::default()
            };
            let request = Handle(WinHttpOpenRequest(
                connect.0,
                &HSTRING::from("GET"),
                &HSTRING::from(parsed.path.as_str()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            ));
            if request.0.is_null() {
                return Err("Could not create HTTP request".into());
            }
            if !follow_redirects {
                let option = WINHTTP_DISABLE_REDIRECTS.to_ne_bytes();
                WinHttpSetOption(
                    Some(request.0),
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    Some(&option),
                )
                .map_err(|e| format!("Could not configure HTTP request: {e}"))?;
            }

            let headers: Vec<u16> = format!("User-Agent: Tachyon\r\nAccept: {accept}\r\n")
                .encode_utf16()
                .collect();
            WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0)
                .map_err(|e| format!("Failed to send request: {e}"))?;
            WinHttpReceiveResponse(request.0, std::ptr::null_mut())
                .map_err(|e| format!("No response received: {e}"))?;

            let mut status: u32 = 0;
            let mut size = std::mem::size_of::<u32>() as u32;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut _),
                &mut size,
                std::ptr::null_mut(),
            )
            .map_err(|e| format!("Failed to read status code: {e}"))?;
            Ok(Response {
                request,
                _connect: connect,
                _session: session,
                status,
            })
        }
    }

    pub fn get(url: &str, accept: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
        let mut body = Vec::new();
        get_into(url, accept, max_bytes, &mut body)?;
        Ok(body)
    }

    pub fn get_into(
        url: &str,
        accept: &str,
        max_bytes: usize,
        sink: &mut impl std::io::Write,
    ) -> Result<(), String> {
        let response = send(url, accept, true)?;
        if !(200..300).contains(&response.status) {
            return Err(format!("Server returned HTTP {}", response.status));
        }
        let request = &response.request;
        unsafe {
            let mut buffer = vec![0u8; 64 * 1024];
            let mut total = 0;
            loop {
                let mut available: u32 = 0;
                WinHttpQueryDataAvailable(request.0, &mut available)
                    .map_err(|e| format!("Read failed: {e}"))?;
                if available == 0 {
                    break;
                }
                let want = (available as usize).min(64 * 1024);

                let mut read: u32 = 0;
                WinHttpReadData(
                    request.0,
                    buffer.as_mut_ptr() as *mut _,
                    want as u32,
                    &mut read,
                )
                .map_err(|e| format!("Read failed: {e}"))?;
                total += read as usize;
                if read == 0 {
                    break;
                }
                if total > max_bytes {
                    return Err(format!("Response exceeded {max_bytes} byte limit"));
                }
                sink.write_all(&buffer[..read as usize])
                    .map_err(|e| format!("Cannot save download: {e}"))?;
            }
            Ok(())
        }
    }

    pub fn redirect_target(url: &str) -> Result<String, String> {
        let response = send(url, "*/*", false)?;
        if !(300..400).contains(&response.status) {
            return Err(format!(
                "Server returned HTTP {}, expected redirect",
                response.status
            ));
        }
        let mut buffer = vec![0u16; 4096];
        let mut size = (buffer.len() * 2) as u32;
        unsafe {
            WinHttpQueryHeaders(
                response.request.0,
                WINHTTP_QUERY_LOCATION,
                PCWSTR::null(),
                Some(buffer.as_mut_ptr() as *mut _),
                &mut size,
                std::ptr::null_mut(),
            )
            .map_err(|e| format!("Failed to read redirect location: {e}"))?;
        }
        Ok(String::from_utf16_lossy(&buffer[..size as usize / 2]))
    }
}

#[cfg(not(windows))]
mod imp {
    use std::process::Command;

    pub fn get(url: &str, accept: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
        let out = Command::new("curl")
            .args([
                "-q",
                "-fsSL",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-filesize",
                &max_bytes.to_string(),
                "-A",
                "Tachyon",
                "-H",
                &format!("Accept: {accept}"),
                url,
            ])
            .output()
            .map_err(|e| format!("curl failed: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        if out.stdout.len() > max_bytes {
            return Err(format!("Response exceeded {max_bytes} byte limit"));
        }
        Ok(out.stdout)
    }

    pub fn redirect_target(url: &str) -> Result<String, String> {
        let out = Command::new("curl")
            .args([
                "-q", "-sSI", "--proto", "=https", "-A", "Tachyon", "--", url,
            ])
            .output()
            .map_err(|e| format!("curl failed: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some(loc) = line
                .strip_prefix("location:")
                .or_else(|| line.strip_prefix("Location:"))
            {
                return Ok(loc.trim().to_string());
            }
        }
        Err("No redirect location header returned".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls() {
        let u = parse_url("https://api.github.com/repos/a/b/releases/latest").unwrap();
        assert_eq!(u.host, "api.github.com");
        assert_eq!(u.port, 443);
        assert_eq!(u.path, "/repos/a/b/releases/latest");
        assert!(u.secure);

        let u = parse_url("http://example.com:8080").unwrap();
        assert_eq!(u.port, 8080);
        assert_eq!(u.path, "/");
        assert!(!u.secure);

        assert!(parse_url("ftp://example.com").is_err());
        assert!(parse_url("not a url").is_err());
        assert!(parse_url("https:///path").is_err());
    }
}
