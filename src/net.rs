//! A small HTTPS GET built on WinHTTP (Windows) or curl (macOS/Linux).
//!
//! Used for the update check and for fetching an extension from the Chrome or Edge store without
//! pulling a heavy TLS/HTTP crate into Tachyon.

#[cfg(any(windows, test))]
fn parse_url(input: &str) -> Result<(url::Url, std::borrow::Cow<'_, str>), String> {
    // Parse the authority only. Normalizing the path or query can invalidate a CDN signature.
    let (scheme, rest) = input.split_once("://").ok_or("Missing URL scheme")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, target) = rest.split_at(end);
    if authority.is_empty() || authority.contains('\\') {
        return Err("Invalid URL authority".into());
    }
    let base = url::Url::parse(&input[..scheme.len() + 3 + end]).map_err(|e| e.to_string())?;
    if !matches!(base.scheme(), "http" | "https") {
        return Err(format!("Unsupported protocol: {}", base.scheme()));
    }
    let target = target.split_once('#').map_or(target, |(path, _)| path);
    let path = match target {
        "" => "/".into(),
        query if query.starts_with('?') => format!("/{query}").into(),
        path => path.into(),
    };
    Ok((base, path))
}

#[cfg(any(not(windows), test))]
fn location(headers: &str) -> Option<&str> {
    headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("location").then(|| value.trim())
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
        let (base, path) = parse_url(url)?;
        let host = base.host_str().ok_or("URL has no hostname")?;
        let port = base.port_or_known_default().ok_or("URL has no port")?;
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
            let connect = Handle(WinHttpConnect(session.0, &HSTRING::from(host), port, 0));
            if connect.0.is_null() {
                return Err(format!("Could not connect to {host}"));
            }
            let flags = if base.scheme() == "https" {
                WINHTTP_FLAG_SECURE
            } else {
                Default::default()
            };
            let request = Handle(WinHttpOpenRequest(
                connect.0,
                &HSTRING::from("GET"),
                &HSTRING::from(path.as_ref()),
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
        super::location(&text)
            .map(str::to_owned)
            .ok_or_else(|| "No redirect location header returned".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls() {
        let (u, path) = parse_url("https://api.github.com/repos/a/b/releases/latest").unwrap();
        assert_eq!(u.host_str(), Some("api.github.com"));
        assert_eq!(u.port_or_known_default(), Some(443));
        assert_eq!(path, "/repos/a/b/releases/latest");
        assert_eq!(u.scheme(), "https");

        let (u, path) = parse_url("http://example.com:8080").unwrap();
        assert_eq!(u.port(), Some(8080));
        assert_eq!(path, "/");
        assert_eq!(u.scheme(), "http");

        let (u, path) = parse_url("https://[::1]:8443?download#fragment").unwrap();
        assert_eq!(u.host_str(), Some("[::1]"));
        assert_eq!(u.port(), Some(8443));
        assert_eq!(path, "/?download");
        assert!(parse_url("https://example.com:65536").is_err());

        assert!(parse_url("ftp://example.com").is_err());
        assert!(parse_url("not a url").is_err());
        assert!(parse_url("https:///path").is_err());
    }

    #[test]
    fn redirect_keeps_the_signed_download_target() {
        let headers = "HTTP/1.1 302 Found\r\nContent-Location: other\r\nlOcAtIoN: https://cdn.example/a/%2e/b%2Fc?sig=a+b%3D&x='z'\r\n";
        let (_, path) = parse_url(location(headers).unwrap()).unwrap();
        assert_eq!(path, "/a/%2e/b%2Fc?sig=a+b%3D&x='z'");
    }
}
