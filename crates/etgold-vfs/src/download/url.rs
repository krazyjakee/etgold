//! Download URL validation, redirect resolution and the public-destination DNS guard.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::NextTimeout;

use crate::error::VfsError;

/// Validates a download base URL (e.g. `sv_wwwBaseURL`).
///
/// Accepts only `http://` / `https://` URLs with a well-formed host (DNS name, IPv4, or bracketed
/// IPv6) and optional port; rejects userinfo (`user@host`), queries, fragments, whitespace,
/// control characters, backslashes and non-ASCII text. Destination address policy is enforced
/// separately when the download starts.
pub fn validate_http_url(base_url: &str) -> Result<(), VfsError> {
    parse_http_url(base_url, false)
        .map(|_| ())
        .map_err(|reason| VfsError::InvalidUrl {
            url: base_url.to_owned(),
            reason,
        })
}

/// Returns `true` for globally routable unicast addresses.
///
/// Loopback, unspecified, RFC 1918 / unique-local, link-local (including cloud metadata
/// `169.254.169.254`), carrier-grade NAT, multicast, broadcast, documentation, benchmarking and
/// reserved ranges are not public. IPv4-mapped / NAT64 IPv6 addresses are judged by their
/// embedded IPv4 address.
#[must_use]
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        // 6to4 relay anycast 192.88.99.0/24.
        || (a == 192 && b == 88 && c == 99)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    let seg = ip.segments();
    // NAT64 well-known prefix 64:ff9b::/96.
    if seg[0] == 0x64 && seg[1] == 0xff9b && seg[2..6].iter().all(|&s| s == 0) {
        let [.., hi, lo] = seg;
        let v4 = Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
        return is_public_ipv4(v4);
    }
    // 6to4 2002::/16 embeds an IPv4 address in seg[1..3].
    if seg[0] == 0x2002 {
        let v4 = Ipv4Addr::new(
            (seg[1] >> 8) as u8,
            seg[1] as u8,
            (seg[2] >> 8) as u8,
            seg[2] as u8,
        );
        return is_public_ipv4(v4);
    }
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_multicast()
        // Deprecated IPv4-compatible ::a.b.c.d.
        || seg[..6].iter().all(|&s| s == 0)
        // IPv4-translated ::ffff:0:0:0/96.
        || (seg[..4].iter().all(|&s| s == 0) && seg[4] == 0xffff && seg[5] == 0)
        // NAT64 local-use 64:ff9b:1::/48.
        || (seg[0] == 0x64 && seg[1] == 0xff9b && seg[2] == 1)
        // Discard-only 100::/64.
        || (seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0)
        // Teredo 2001::/32, IETF protocol assignments 2001::/23 (covers benchmarking 2001:2::/48
        // and ORCHIDv2 2001:20::/28).
        || (seg[0] == 0x2001 && (seg[1] & 0xfe00) == 0)
        // Unique local fc00::/7.
        || (seg[0] & 0xfe00) == 0xfc00
        // Link-local fe80::/10 and deprecated site-local fec0::/10.
        || (seg[0] & 0xffc0) == 0xfe80
        || (seg[0] & 0xffc0) == 0xfec0
        // Documentation 2001:db8::/32.
        || (seg[0] == 0x2001 && seg[1] == 0x0db8))
}

/// Components of a validated `http(s)://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedUrl {
    pub(crate) https: bool,
    /// `host[:port]` as written (IPv6 hosts keep their brackets).
    pub(crate) authority: String,
    /// Lowercase host without IPv6 brackets.
    pub(crate) host: String,
    /// Path (and query, when allowed) after the authority; may be empty.
    pub(crate) path: String,
}

/// Strict `http(s)://host[:port][/path]` parser. `allow_query` permits a `?query` (redirect
/// targets such as signed CDN URLs); fragments and userinfo are always rejected.
pub(crate) fn parse_http_url(url: &str, allow_query: bool) -> Result<ParsedUrl, &'static str> {
    let url = url.trim();
    if url.is_empty() {
        return Err("URL is empty");
    }
    if url
        .bytes()
        .any(|b| !b.is_ascii() || b.is_ascii_control() || b == b' ' || b == b'\\')
    {
        return Err("URL contains whitespace, control, backslash, or non-ASCII characters");
    }
    let lower = url.to_ascii_lowercase();
    let (https, rest) = if lower.starts_with("https://") {
        (true, &url["https://".len()..])
    } else if lower.starts_with("http://") {
        (false, &url["http://".len()..])
    } else {
        return Err("only http:// and https:// URLs are allowed");
    };
    if rest.contains('#') {
        return Err("URL fragments are not allowed");
    }
    if !allow_query && rest.contains('?') {
        return Err("URL queries are not allowed");
    }
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    if authority.is_empty() {
        return Err("URL is missing a host");
    }
    if authority.contains('@') {
        return Err("URL userinfo is not allowed");
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (host, after) = v6.split_once(']').ok_or("malformed IPv6 host")?;
        if host.parse::<Ipv6Addr>().is_err() {
            return Err("malformed IPv6 host");
        }
        (host, after)
    } else {
        let host_end = authority.find(':').unwrap_or(authority.len());
        let host = &authority[..host_end];
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        {
            return Err("URL host contains invalid characters");
        }
        (host, &authority[host_end..])
    };
    if !port.is_empty() {
        let digits = port.strip_prefix(':').ok_or("malformed URL port")?;
        if digits.is_empty() || digits.parse::<u16>().is_err() {
            return Err("malformed URL port");
        }
    }
    Ok(ParsedUrl {
        https,
        authority: authority.to_owned(),
        host: host.to_ascii_lowercase(),
        path: path.to_owned(),
    })
}

/// Resolves an HTTP `Location` header against the current URL (fragments are dropped).
pub(super) fn resolve_redirect(current: &ParsedUrl, location: &str) -> String {
    let location = location.trim();
    let location = location.split('#').next().unwrap_or_default();
    let scheme = if current.https { "https" } else { "http" };
    // Any `scheme:` prefix makes the location absolute; non-HTTP schemes are then rejected by
    // the parser instead of being glued onto the current path.
    let has_scheme = location.split_once(':').is_some_and(|(prefix, _)| {
        prefix.starts_with(|c: char| c.is_ascii_alphabetic())
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    });
    if has_scheme {
        location.to_owned()
    } else if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else if location.starts_with('/') {
        format!("{scheme}://{}{location}", current.authority)
    } else {
        let path = current.path.split('?').next().unwrap_or_default();
        let dir = path.rfind('/').map_or("", |i| &path[..i]);
        format!("{scheme}://{}{dir}/{location}", current.authority)
    }
}

/// DNS resolver that drops non-public addresses (unless allowed), so DNS names cannot be used to
/// reach loopback / private / link-local services. Applies to every connection, including
/// redirect hops; the user's own configured proxy is exempt.
#[derive(Debug)]
pub(super) struct DestinationResolver {
    pub(super) inner: DefaultResolver,
    pub(super) allow_private: bool,
}

impl Resolver for DestinationResolver {
    fn resolve(
        &self,
        uri: &Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addrs = self.inner.resolve(uri, config, timeout)?;
        let is_proxy = config
            .proxy()
            .is_some_and(|proxy| uri.host() == Some(proxy.host()));
        if self.allow_private || is_proxy {
            return Ok(addrs);
        }
        let mut public = self.inner.empty();
        for addr in addrs.iter().filter(|addr| is_public_ip(addr.ip())) {
            public.push(*addr);
        }
        if public.is_empty() {
            return Err(ureq::Error::BadUri(format!(
                "{} resolves only to loopback, private, or link-local addresses",
                uri.host().unwrap_or_default()
            )));
        }
        Ok(public)
    }
}

/// Percent-encodes a sanitized `<mod>/<file>.pk3` path for an HTTP request line: RFC 3986
/// `pchar`s and `/` pass through, anything else (`#`, `%`, `^`...) becomes `%XX`.
pub(super) fn percent_encode_path(path: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'/' | b'-'
                    | b'.'
                    | b'_'
                    | b'~'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b':'
                    | b'@'
            )
        {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(url: &str) -> ParsedUrl {
        parse_http_url(url, true).unwrap()
    }

    #[test]
    fn redirect_locations_resolve_against_the_current_url() {
        let cur = parsed("https://dl.example.com:8443/et/etmain/map.pk3");
        assert_eq!(
            resolve_redirect(&cur, "/mirror/etmain/map.pk3"),
            "https://dl.example.com:8443/mirror/etmain/map.pk3"
        );
        assert_eq!(
            resolve_redirect(&cur, "other.pk3#frag"),
            "https://dl.example.com:8443/et/etmain/other.pk3"
        );
        assert_eq!(
            resolve_redirect(&cur, "//cdn.example.net/x.pk3"),
            "https://cdn.example.net/x.pk3"
        );
        assert_eq!(
            resolve_redirect(&cur, "HTTP://cdn.example.net/x.pk3"),
            "HTTP://cdn.example.net/x.pk3"
        );
        // Foreign schemes stay absolute so the parser rejects them.
        let foreign = resolve_redirect(&cur, "file:///etc/passwd");
        assert!(parse_http_url(&foreign, true).is_err());
    }

    #[test]
    fn redirect_targets_allow_queries_but_never_userinfo_or_fragments() {
        let signed = parsed("https://cdn.example.net/x.pk3?sig=abc");
        assert_eq!(signed.host, "cdn.example.net");
        assert_eq!(signed.path, "/x.pk3?sig=abc");
        assert!(parse_http_url("https://cdn.example.net/x.pk3?sig=abc", false).is_err());
        assert!(parse_http_url("https://u:p@cdn.example.net/x.pk3", true).is_err());
        assert!(parse_http_url("https://cdn.example.net/x.pk3#f", true).is_err());
        let v6 = parsed("http://[FE80::1]:8080/a");
        assert_eq!((v6.host.as_str(), v6.https), ("fe80::1", false));
    }
}
