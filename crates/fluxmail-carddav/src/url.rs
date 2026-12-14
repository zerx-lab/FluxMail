//! The little URL work CardDAV needs: an `href` a server names is resolved
//! against the URL it came from, and two are compared by what they name.

use fluxmail_engine::credential_origin_allowed;
use percent_encoding::percent_decode_str;

/// The length of the `scheme://authority` that starts `url`.
fn origin_len(url: &str) -> Option<usize> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    Some(scheme.len() + 3 + authority)
}

/// `scheme://authority` of `url`, as written.
pub(crate) fn origin(url: &str) -> Option<&str> {
    url.get(..origin_len(url)?)
}

/// The path of `url` without query or fragment; `/` when it has none.
pub(crate) fn path(url: &str) -> &str {
    let rest = origin_len(url)
        .and_then(|length| url.get(length..))
        .unwrap_or(url);
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    match rest.get(..end) {
        Some("") | None => "/",
        Some(path) => path,
    }
}

/// What the request line names for `url`: its path and query, `/` when it
/// has neither.
pub(crate) fn request_target(url: &str) -> String {
    let rest = origin_len(url)
        .and_then(|length| url.get(length..))
        .unwrap_or(url);
    let rest = rest.split('#').next().unwrap_or_default();
    if rest.is_empty() || rest.starts_with('?') {
        format!("/{rest}")
    } else {
        rest.to_owned()
    }
}

/// Scheme, host and port of `url`, lowercase and with the scheme's default
/// port made explicit.
fn canonical(url: &str) -> Option<(String, String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest.get(..end)?;
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let default = match scheme.as_str() {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port))
            if port.bytes().all(|byte| byte.is_ascii_digit()) && !port.is_empty() =>
        {
            (host, port.parse().ok()?)
        }
        _ => (authority, default),
    };
    Some((scheme, host.to_ascii_lowercase(), port))
}

/// Whether both URLs are on the same scheme, host and port.
pub(crate) fn same_origin(target: &str, configured: &str) -> bool {
    match (canonical(target), canonical(configured)) {
        (
            Some((scheme, host, port)),
            Some((configured_scheme, configured_host, configured_port)),
        ) => credential_origin_allowed(
            scheme == configured_scheme,
            host == configured_host,
            configured_port,
            port,
        ),
        _ => false,
    }
}

/// `reference`, the way a server wrote an `href` or a `Location`, as an
/// absolute URL, relative to `base` (the URL it came from).
pub(crate) fn resolve(base: &str, reference: &str) -> String {
    let reference = reference.trim();
    let starts = |prefix: &str| {
        reference
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    if starts("https://") || starts("http://") {
        return reference.to_owned();
    }
    let origin = origin(base).unwrap_or_default();
    if let Some(rest) = reference.strip_prefix("//") {
        let scheme = base.split_once(':').map_or("https", |(scheme, _)| scheme);
        return format!("{scheme}://{rest}");
    }
    if reference.starts_with('/') {
        return format!("{origin}{reference}");
    }
    let base_path = path(base);
    let directory = base_path
        .rsplit_once('/')
        .map_or("/", |(directory, _)| directory);
    format!("{origin}{directory}/{reference}")
}

/// The path of `url`, percent-decoded and without a trailing `/`: what two
/// spellings of one resource have in common.
fn identity(url: &str) -> String {
    let decoded = percent_decode_str(path(url)).decode_utf8_lossy();
    decoded.trim_end_matches('/').to_owned()
}

/// Whether two URLs name the same resource: the same path, however it is
/// percent-encoded and whether or not it ends in `/`.
pub(crate) fn same_resource(a: &str, b: &str) -> bool {
    identity(a) == identity(b)
}

/// `url` with a trailing `/`: how a collection is written.
pub(crate) fn as_collection(url: &str) -> String {
    if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    }
}

/// The last non-empty segment of the path of `url`, decoded.
pub(crate) fn last_segment(url: &str) -> Option<String> {
    let decoded = identity(url);
    let segment = decoded.rsplit('/').find(|segment| !segment.is_empty())?;
    Some(segment.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hrefs_resolve_against_the_url_they_came_from() {
        let base = "https://dav.example.com:8443/dav/books/ada/";
        assert_eq!(
            resolve(base, "/dav/books/ada/main/"),
            "https://dav.example.com:8443/dav/books/ada/main/"
        );
        assert_eq!(
            resolve(base, "main/a.vcf"),
            "https://dav.example.com:8443/dav/books/ada/main/a.vcf"
        );
        assert_eq!(
            resolve(base, "HTTPS://other.example.org/x"),
            "HTTPS://other.example.org/x"
        );
        assert_eq!(
            resolve(base, "//cdn.example.org/x"),
            "https://cdn.example.org/x"
        );
        assert_eq!(
            resolve("https://dav.example.com", "/a"),
            "https://dav.example.com/a"
        );
    }

    #[test]
    fn origins_ignore_case_userinfo_and_the_default_port() {
        assert!(same_origin(
            "https://Dav.Example.com/a",
            "https://dav.example.com:443/b"
        ));
        assert!(same_origin(
            "https://ada@dav.example.com/a",
            "https://dav.example.com/"
        ));
        assert!(!same_origin(
            "https://dav.example.com/",
            "http://dav.example.com/"
        ));
        assert!(!same_origin(
            "https://dav.example.com/",
            "https://dav.example.com:8443/"
        ));
        assert!(!same_origin(
            "https://dav.example.com/",
            "https://evil.example.org/"
        ));
        assert!(same_origin("http://[::1]:8080/a", "http://[::1]:8080/b"));
    }

    #[test]
    fn resources_compare_by_decoded_path() {
        assert!(same_resource("https://h/dav/a%20b/", "https://h/dav/a b"));
        assert!(!same_resource("https://h/dav/a", "https://h/dav/b"));
        assert_eq!(path("https://h"), "/");
        assert_eq!(path("https://h/a/b?x=1#y"), "/a/b");
        assert_eq!(last_segment("https://h/dav/a%20b/").as_deref(), Some("a b"));
    }
}
