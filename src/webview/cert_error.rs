//! Pending certificate error callbacks for invalid or self-signed HTTPS loads.
//! CEF invokes `on_certificate_error` on the browser UI thread; only that thread touches this.

use super::*;
use crate::url_input;

/// Details extracted from CEF when a main-frame HTTPS certificate fails validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertErrorInfo {
    pub url: String,
    pub host: String,
    pub error_code: i32,
    pub code_name: String,
    pub reason: String,
    pub subject: String,
    pub issuer: String,
    pub detail: String,
}

impl CertErrorInfo {
    pub fn can_proceed(&self) -> bool {
        self.error_code != Errorcode::CERT_REVOKED.get_raw()
            && self.error_code != Errorcode::CERT_KNOWN_INTERCEPTION_BLOCKED.get_raw()
    }
}

pub(super) trait CertDecision {
    fn cont(self);
    fn cancel(self);
}

impl CertDecision for Callback {
    fn cont(self) {
        cef::ImplCallback::cont(&self);
    }

    fn cancel(self) {
        cef::ImplCallback::cancel(&self);
    }
}

/// Holds an unanswered certificate callback. Dropping without answering cancels it so CEF
/// never leaks a pending request or silently bypasses TLS validation.
pub(super) struct PendingCert<C: CertDecision> {
    info: CertErrorInfo,
    callback: Option<C>,
}

impl<C: CertDecision> PendingCert<C> {
    pub(super) fn new(info: CertErrorInfo, callback: C) -> Self {
        Self {
            info,
            callback: Some(callback),
        }
    }

    pub(super) fn info(&self) -> &CertErrorInfo {
        &self.info
    }

    pub(super) fn finish(mut self, proceed: bool) -> bool {
        if let Some(callback) = self.callback.take() {
            if proceed && self.info.can_proceed() {
                callback.cont();
                return true;
            }
            callback.cancel();
        }
        false
    }
}

impl<C: CertDecision> Drop for PendingCert<C> {
    fn drop(&mut self) {
        if let Some(callback) = self.callback.take() {
            callback.cancel();
        }
    }
}

pub(super) type Pending = PendingCert<Callback>;

/// Extracts a display host from `url`, falling back to the URL when no host is present.
pub(super) fn extract_host(url: &str) -> String {
    url_input::host_slice(url)
        .filter(|h| !h.is_empty())
        .unwrap_or(url)
        .to_string()
}

/// Compares two URLs ignoring fragments and treating an empty path on http(s) as `/`.
pub(super) fn same_document_url(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let normalize = |url: &str| {
        let base = url.split_once('#').map_or(url, |(u, _)| u);
        if let Some((scheme, rest)) = base.split_once("://") {
            let trimmed = rest.strip_suffix('/').unwrap_or(rest);
            if !trimmed.contains(['/', '?']) {
                return (scheme.to_ascii_lowercase(), format!("{trimmed}/"));
            }
            return (scheme.to_ascii_lowercase(), rest.to_string());
        }
        (String::new(), base.to_string())
    };
    normalize(a) == normalize(b)
}

/// Whether `on_certificate_error` may surface an interactive warning to the user.
/// Fails closed for DevTools, closing views, agent tabs, non-HTTPS URLs, and subresources.
pub(super) fn can_prompt(
    tab: TabId,
    closing: bool,
    is_agent: bool,
    cert_nav_url: Option<&str>,
    request_url: &str,
) -> bool {
    if tab == 0 || closing || is_agent {
        return false;
    }
    let is_https = request_url
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"));
    if !is_https {
        return false;
    }
    cert_nav_url.is_some_and(|nav| same_document_url(nav, request_url))
}

pub(super) fn is_self_signed(subject: &str, issuer: &str) -> bool {
    let s = subject.trim();
    let i = issuer.trim();
    !s.is_empty() && s == i
}

pub(super) fn is_cert_error_code(code: Errorcode) -> bool {
    matches!(
        code,
        Errorcode::CERT_COMMON_NAME_INVALID
            | Errorcode::CERT_DATE_INVALID
            | Errorcode::CERT_AUTHORITY_INVALID
            | Errorcode::CERT_CONTAINS_ERRORS
            | Errorcode::CERT_NO_REVOCATION_MECHANISM
            | Errorcode::CERT_UNABLE_TO_CHECK_REVOCATION
            | Errorcode::CERT_REVOKED
            | Errorcode::CERT_INVALID
            | Errorcode::CERT_WEAK_SIGNATURE_ALGORITHM
            | Errorcode::CERT_NON_UNIQUE_NAME
            | Errorcode::CERT_WEAK_KEY
            | Errorcode::CERT_NAME_CONSTRAINT_VIOLATION
            | Errorcode::CERT_VALIDITY_TOO_LONG
            | Errorcode::CERTIFICATE_TRANSPARENCY_REQUIRED
            | Errorcode::CERT_KNOWN_INTERCEPTION_BLOCKED
            | Errorcode::CERT_SELF_SIGNED_LOCAL_NETWORK
    )
}

/// Returns `(human_reason, symbolic_error_name)` for a CEF certificate error code.
pub(super) fn describe_cert_error(
    code: Errorcode,
    subject: &str,
    issuer: &str,
) -> (&'static str, &'static str) {
    match code {
        Errorcode::CERT_COMMON_NAME_INVALID => {
            ("certificate name mismatch", "ERR_CERT_COMMON_NAME_INVALID")
        }
        Errorcode::CERT_DATE_INVALID => (
            "certificate expired or not yet valid",
            "ERR_CERT_DATE_INVALID",
        ),
        Errorcode::CERT_AUTHORITY_INVALID => {
            let reason = if is_self_signed(subject, issuer) {
                "self-signed certificate"
            } else {
                "untrusted certificate authority"
            };
            (reason, "ERR_CERT_AUTHORITY_INVALID")
        }
        Errorcode::CERT_SELF_SIGNED_LOCAL_NETWORK => (
            "self-signed certificate on local network",
            "ERR_CERT_SELF_SIGNED_LOCAL_NETWORK",
        ),
        Errorcode::CERT_REVOKED => ("certificate has been revoked", "ERR_CERT_REVOKED"),
        Errorcode::CERT_INVALID => ("invalid certificate", "ERR_CERT_INVALID"),
        Errorcode::CERT_CONTAINS_ERRORS => {
            ("certificate contains errors", "ERR_CERT_CONTAINS_ERRORS")
        }
        Errorcode::CERT_NO_REVOCATION_MECHANISM => (
            "no revocation check available",
            "ERR_CERT_NO_REVOCATION_MECHANISM",
        ),
        Errorcode::CERT_UNABLE_TO_CHECK_REVOCATION => (
            "unable to check revocation status",
            "ERR_CERT_UNABLE_TO_CHECK_REVOCATION",
        ),
        Errorcode::CERT_WEAK_SIGNATURE_ALGORITHM => (
            "weak signature algorithm",
            "ERR_CERT_WEAK_SIGNATURE_ALGORITHM",
        ),
        Errorcode::CERT_NON_UNIQUE_NAME => {
            ("non-unique certificate name", "ERR_CERT_NON_UNIQUE_NAME")
        }
        Errorcode::CERT_WEAK_KEY => ("weak encryption key", "ERR_CERT_WEAK_KEY"),
        Errorcode::CERT_NAME_CONSTRAINT_VIOLATION => (
            "certificate name constraint violation",
            "ERR_CERT_NAME_CONSTRAINT_VIOLATION",
        ),
        Errorcode::CERT_VALIDITY_TOO_LONG => (
            "certificate validity period is too long",
            "ERR_CERT_VALIDITY_TOO_LONG",
        ),
        Errorcode::CERTIFICATE_TRANSPARENCY_REQUIRED => (
            "missing certificate transparency proof",
            "ERR_CERTIFICATE_TRANSPARENCY_REQUIRED",
        ),
        Errorcode::CERT_KNOWN_INTERCEPTION_BLOCKED => (
            "connection blocked due to known interception",
            "ERR_CERT_KNOWN_INTERCEPTION_BLOCKED",
        ),
        _ => ("invalid certificate", "ERR_CERT_ERROR"),
    }
}

pub(super) fn format_detail(
    code_name: &str,
    error_code: i32,
    subject: &str,
    issuer: &str,
) -> String {
    let mut lines = vec![format!("Error: {code_name} ({error_code})")];
    if !subject.trim().is_empty() {
        lines.push(format!("Subject: {}", subject.trim()));
    }
    if !issuer.trim().is_empty() {
        lines.push(format!("Issuer: {}", issuer.trim()));
    }
    lines.join("\n")
}

fn principal_name(principal: Option<X509CertPrincipal>) -> String {
    let Some(principal) = principal else {
        return String::new();
    };
    let common = CefString::from(&principal.common_name())
        .to_string()
        .trim()
        .to_string();
    if !common.is_empty() {
        return common;
    }
    CefString::from(&principal.display_name())
        .to_string()
        .trim()
        .to_string()
}

pub(crate) fn info_from_cef(
    cert_error: Errorcode,
    request_url: &str,
    ssl_info: Option<&mut Sslinfo>,
) -> CertErrorInfo {
    let cert = ssl_info.and_then(|info| info.x509_certificate());
    let subject = cert
        .as_ref()
        .map_or_else(String::new, |c| principal_name(c.subject()));
    let issuer = cert
        .as_ref()
        .map_or_else(String::new, |c| principal_name(c.issuer()));
    let (reason, code_name) = describe_cert_error(cert_error, &subject, &issuer);
    let error_code = cert_error.get_raw();
    let detail = format_detail(code_name, error_code, &subject, &issuer);
    CertErrorInfo {
        url: request_url.to_string(),
        host: extract_host(request_url),
        error_code,
        code_name: code_name.to_string(),
        reason: reason.to_string(),
        subject,
        issuer,
        detail,
    }
}

/// Load callbacks for a previous page can arrive after the next request starts.
pub(super) fn finish_nav(cdp: &RefCell<CdpState>, url: Option<&str>) {
    let pending = {
        let mut state = cdp.borrow_mut();
        let Some((nav, finished)) = state.cert_nav_url.as_deref().zip(url) else {
            return;
        };
        if !same_document_url(nav, finished) {
            return;
        }
        state.cert_nav_url = None;
        state.cert_error.take()
    };
    // Drop cancels the callback outside the borrow, as CEF may reenter.
    drop(pending);
}

pub(super) fn cancel(cdp: &RefCell<CdpState>) {
    let pending = {
        let mut state = cdp.borrow_mut();
        let pending = state.cert_error.take();
        if let Some(ref req) = pending {
            state.canceled_cert_url = Some(req.info().url.clone());
        }
        pending
    };
    if let Some(pending) = pending {
        pending.finish(false);
    }
}

pub(super) fn cancel_nav(cdp: &RefCell<CdpState>) {
    let pending = {
        let mut state = cdp.borrow_mut();
        state.cert_nav_url = None;
        let pending = state.cert_error.take();
        if let Some(ref req) = pending {
            state.canceled_cert_url = Some(req.info().url.clone());
        }
        pending
    };
    if let Some(pending) = pending {
        pending.finish(false);
    }
}

impl WebView {
    pub fn has_cert_error(&self, info: &CertErrorInfo) -> bool {
        self.cdp
            .borrow()
            .cert_error
            .as_ref()
            .is_some_and(|p| p.info() == info)
    }
}

/// Marks whether this view belongs to an AI agent tab. Turning it on cancels any pending
/// certificate prompt immediately so agent tabs never display or accept certificate bypasses.
pub(super) fn set_agent(cdp: &RefCell<CdpState>, is_agent: bool) {
    let pending = {
        let mut state = cdp.borrow_mut();
        state.is_agent = is_agent;
        if is_agent {
            let pending = state.cert_error.take();
            if let Some(ref req) = pending {
                state.canceled_cert_url = Some(req.info().url.clone());
            }
            pending
        } else {
            None
        }
    };
    if let Some(pending) = pending {
        pending.finish(false);
    }
}

impl WebView {
    pub fn cancel_cert_error(&self) {
        cancel(&self.cdp);
    }

    /// Only continue the request whose certificate details the user saw.
    pub fn proceed_cert_error(&self, displayed: &CertErrorInfo) -> bool {
        let pending = {
            let mut state = self.cdp.borrow_mut();
            if state.is_agent
                || state.closing
                || state
                    .cert_error
                    .as_ref()
                    .is_none_or(|p| p.info() != displayed)
            {
                return false;
            }
            state.canceled_cert_url = None;
            state.cert_error.take()
        };
        let continued = pending.is_some_and(|p| p.finish(true));
        if continued {
            arm_pump(Instant::now());
        }
        continued
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    #[derive(Clone, Default)]
    struct MockDecision {
        continued: Rc<Cell<u32>>,
        canceled: Rc<Cell<u32>>,
    }

    impl CertDecision for MockDecision {
        fn cont(self) {
            self.continued.set(self.continued.get() + 1);
        }

        fn cancel(self) {
            self.canceled.set(self.canceled.get() + 1);
        }
    }

    fn sample_info(url: &str) -> CertErrorInfo {
        CertErrorInfo {
            url: url.to_string(),
            host: extract_host(url),
            error_code: Errorcode::CERT_AUTHORITY_INVALID.get_raw(),
            code_name: "ERR_CERT_AUTHORITY_INVALID".into(),
            reason: "self-signed certificate".into(),
            subject: "192.168.1.1".into(),
            issuer: "192.168.1.1".into(),
            detail: format_detail(
                "ERR_CERT_AUTHORITY_INVALID",
                Errorcode::CERT_AUTHORITY_INVALID.get_raw(),
                "192.168.1.1",
                "192.168.1.1",
            ),
        }
    }

    #[test]
    fn host_extraction_handles_ips_ports_domains_and_ipv6() {
        assert_eq!(extract_host("https://192.168.1.1/"), "192.168.1.1");
        assert_eq!(
            extract_host("https://192.168.1.1:8443/admin"),
            "192.168.1.1"
        );
        assert_eq!(extract_host("https://localhost:8443/app?a=1"), "localhost");
        assert_eq!(extract_host("https://[::1]:8443/"), "::1");
        assert_eq!(
            extract_host("https://Expired.BadSSL.com/"),
            "Expired.BadSSL.com"
        );
        assert_eq!(
            extract_host("https://user:pass@router.local:443/"),
            "router.local"
        );
        assert_eq!(extract_host("not-a-url"), "not-a-url");
    }

    #[test]
    fn error_descriptions_and_self_signed_detection() {
        assert_eq!(
            describe_cert_error(Errorcode::CERT_DATE_INVALID, "example.com", "CA"),
            (
                "certificate expired or not yet valid",
                "ERR_CERT_DATE_INVALID"
            )
        );
        assert_eq!(
            describe_cert_error(Errorcode::CERT_COMMON_NAME_INVALID, "other.com", "CA"),
            ("certificate name mismatch", "ERR_CERT_COMMON_NAME_INVALID")
        );
        assert_eq!(
            describe_cert_error(
                Errorcode::CERT_AUTHORITY_INVALID,
                "192.168.1.1",
                "192.168.1.1"
            ),
            ("self-signed certificate", "ERR_CERT_AUTHORITY_INVALID")
        );
        assert_eq!(
            describe_cert_error(
                Errorcode::CERT_AUTHORITY_INVALID,
                "internal.local",
                "Homelab Root CA"
            ),
            (
                "untrusted certificate authority",
                "ERR_CERT_AUTHORITY_INVALID"
            )
        );
        assert_eq!(
            describe_cert_error(Errorcode::CERT_AUTHORITY_INVALID, "", ""),
            (
                "untrusted certificate authority",
                "ERR_CERT_AUTHORITY_INVALID"
            )
        );
        assert_eq!(
            describe_cert_error(Errorcode::CERT_REVOKED, "revoked.badssl.com", "CA"),
            ("certificate has been revoked", "ERR_CERT_REVOKED")
        );
        assert_eq!(
            describe_cert_error(
                Errorcode::CERT_SELF_SIGNED_LOCAL_NETWORK,
                "nas.local",
                "nas.local"
            ),
            (
                "self-signed certificate on local network",
                "ERR_CERT_SELF_SIGNED_LOCAL_NETWORK"
            )
        );
        let detail = format_detail(
            "ERR_CERT_AUTHORITY_INVALID",
            -202,
            "192.168.1.1",
            "192.168.1.1",
        );
        assert!(detail.contains("Error: ERR_CERT_AUTHORITY_INVALID (-202)"));
        assert!(detail.contains("Subject: 192.168.1.1"));
        assert!(detail.contains("Issuer: 192.168.1.1"));
        assert!(!detail.contains('—'));
        assert!(!detail.contains('|'));
    }

    #[test]
    fn prompt_eligibility_denies_agents_devtools_closing_http_and_subresources() {
        let url = "https://192.168.1.1/";
        assert!(can_prompt(1, false, false, Some(url), url));
        assert!(can_prompt(
            1,
            false,
            false,
            Some("https://192.168.1.1"),
            "https://192.168.1.1/#top"
        ));
        assert!(!can_prompt(0, false, false, Some(url), url));
        assert!(!can_prompt(1, true, false, Some(url), url));
        assert!(!can_prompt(1, false, true, Some(url), url));
        assert!(!can_prompt(1, false, false, None, url));
        assert!(!can_prompt(
            1,
            false,
            false,
            Some("https://good.example/"),
            "https://bad-cert.example/script.js"
        ));
        assert!(!can_prompt(
            1,
            false,
            false,
            Some("http://192.168.1.1/"),
            "http://192.168.1.1/"
        ));
    }

    #[test]
    fn revoked_and_known_intercepted_certificates_cannot_be_continued() {
        for code in [
            Errorcode::CERT_REVOKED,
            Errorcode::CERT_KNOWN_INTERCEPTION_BLOCKED,
        ] {
            let cb = MockDecision::default();
            let info = info_from_cef(code, "https://blocked.test/", None);
            assert!(!info.can_proceed());
            assert!(!PendingCert::new(info, cb.clone()).finish(true));
            assert_eq!(cb.continued.get(), 0);
            assert_eq!(cb.canceled.get(), 1);
        }
    }

    #[test]
    fn late_or_unknown_load_results_preserve_the_new_certificate_navigation() {
        let window = NativeWindow(unsafe { std::mem::zeroed() });
        let cdp = RefCell::new(CdpState::new(1, window));
        let url = "https://router.test/new";
        cdp.borrow_mut().cert_nav_url = Some(url.into());
        for old in [Some("https://router.test/old"), None, Some("about:blank")] {
            finish_nav(&cdp, old);
            assert!(can_prompt(
                1,
                false,
                false,
                cdp.borrow().cert_nav_url.as_deref(),
                url
            ));
        }
        finish_nav(&cdp, Some("https://router.test/new#top"));
        assert!(cdp.borrow().cert_nav_url.is_none());
    }

    #[test]
    fn pending_callback_settles_once_and_cancels_on_drop() {
        let proceed_cb = MockDecision::default();
        let pending = PendingCert::new(sample_info("https://localhost:8443/"), proceed_cb.clone());
        pending.finish(true);
        assert_eq!(proceed_cb.continued.get(), 1);
        assert_eq!(proceed_cb.canceled.get(), 0);

        let cancel_cb = MockDecision::default();
        let pending = PendingCert::new(sample_info("https://192.168.1.1/"), cancel_cb.clone());
        pending.finish(false);
        assert_eq!(cancel_cb.continued.get(), 0);
        assert_eq!(cancel_cb.canceled.get(), 1);

        let drop_cb = MockDecision::default();
        {
            let _pending = PendingCert::new(sample_info("https://192.168.1.1/"), drop_cb.clone());
        }
        assert_eq!(drop_cb.continued.get(), 0);
        assert_eq!(drop_cb.canceled.get(), 1);

        // Replacing a pending callback (navigation or second error) cancels the old one.
        let first_cb = MockDecision::default();
        let second_cb = MockDecision::default();
        let mut slot = Some(PendingCert::new(
            sample_info("https://192.168.1.1/"),
            first_cb.clone(),
        ));
        if let Some(old) = slot.replace(PendingCert::new(
            sample_info("https://localhost:8443/"),
            second_cb.clone(),
        )) {
            old.finish(false);
        }
        assert_eq!(first_cb.canceled.get(), 1);
        assert_eq!(first_cb.continued.get(), 0);
        assert_eq!(second_cb.canceled.get(), 0);
        drop(slot);
        assert_eq!(second_cb.canceled.get(), 1);
    }

    #[test]
    fn url_comparison_ignores_fragments_and_root_trailing_slash() {
        assert!(same_document_url(
            "https://localhost:8443",
            "https://localhost:8443/"
        ));
        assert!(same_document_url(
            "https://192.168.1.1/status#lan",
            "https://192.168.1.1/status"
        ));
        assert!(!same_document_url(
            "https://192.168.1.1/a",
            "https://192.168.1.1/b"
        ));
        assert!(!same_document_url(
            "https://192.168.1.1:8443/",
            "https://192.168.1.1:9443/"
        ));
        assert!(!same_document_url(
            "http://192.168.1.1/",
            "https://192.168.1.1/"
        ));
    }

    #[test]
    fn cert_error_codes_are_recognized() {
        assert!(is_cert_error_code(Errorcode::CERT_AUTHORITY_INVALID));
        assert!(is_cert_error_code(Errorcode::CERT_DATE_INVALID));
        assert!(is_cert_error_code(Errorcode::CERT_COMMON_NAME_INVALID));
        assert!(is_cert_error_code(Errorcode::CERT_REVOKED));
        assert!(is_cert_error_code(
            Errorcode::CERT_SELF_SIGNED_LOCAL_NETWORK
        ));
        assert!(!is_cert_error_code(Errorcode::ABORTED));
        assert!(!is_cert_error_code(Errorcode::SOCKET_NOT_CONNECTED));
    }
}
