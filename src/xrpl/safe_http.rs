//! SSRF-guarded HTTP fetch helpers shared by NFT image and `xrp-ledger.toml` fetches.

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;

use futures::StreamExt;
use reqwest::Url;

/// Result of one guarded fetch. Non-2xx statuses are returned, not turned into errors.
#[derive(Debug)]
pub(super) struct Fetched {
    pub status: u16,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// Fetch one untrusted URL over (possibly redirecting) HTTP hops, reading at most
/// `max_bytes`. Each hop derives its client through `client_for` — in production
/// [`client_for_url`], which re-runs the SSRF guard for every redirect target.
/// Shared by NFT image and `xrp-ledger.toml` fetches.
pub(super) async fn fetch_via(
    mut current: Url,
    max_bytes: usize,
    client_for: impl for<'a> Fn(
        &'a Url,
    ) -> Pin<
        Box<dyn Future<Output = color_eyre::Result<reqwest::Client>> + Send + 'a>,
    >,
) -> color_eyre::Result<Fetched> {
    let limit_msg = || {
        if max_bytes >= 1024 * 1024 && max_bytes.is_multiple_of(1024 * 1024) {
            format!("resource exceeds {} MiB limit", max_bytes / (1024 * 1024))
        } else if max_bytes >= 1024 && max_bytes.is_multiple_of(1024) {
            format!("resource exceeds {} KiB limit", max_bytes / 1024)
        } else {
            format!("resource exceeds {max_bytes} bytes limit")
        }
    };
    for redirect_count in 0..=5 {
        let client = client_for(&current).await?;
        let response = client.get(current.clone()).send().await?;
        if response.status().is_redirection() {
            if redirect_count == 5 {
                return Err(color_eyre::eyre::eyre!("resource exceeded redirect limit"));
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or_else(|| color_eyre::eyre::eyre!("redirect has no location"))?
                .to_str()
                .map_err(|_| color_eyre::eyre::eyre!("redirect location is invalid"))?;
            current = next_hop(&current, location)?;
            continue;
        }
        let status = response.status().as_u16();
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            return Err(color_eyre::eyre::eyre!(limit_msg()));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let mut stream = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if bytes.len().saturating_add(chunk.len()) > max_bytes {
                return Err(color_eyre::eyre::eyre!(limit_msg()));
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(Fetched {
            status,
            content_type,
            bytes,
        });
    }
    unreachable!("redirect loop returns on every iteration")
}

/// Client for one hop of an untrusted URL: resolves the host, rejects non-public
/// addresses, and pins the connection to the checked address. Proxies are disabled:
/// a proxy would re-resolve the hostname itself and bypass the pin (DNS rebinding).
pub(super) async fn client_for_url(url: &Url) -> color_eyre::Result<reqwest::Client> {
    let host = url
        .host_str()
        .ok_or_else(|| color_eyre::eyre::eyre!("URL has no host"))?;
    let port = url.port_or_known_default().unwrap_or(443);
    // `host_str` keeps the brackets of an IPv6 literal ("[::1]"); they are not part of the address.
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    let addresses: Vec<SocketAddr> = if let Ok(ip) = bare_host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((host, port)).await?.collect()
    };
    if addresses.is_empty()
        || addresses
            .iter()
            .any(|address| is_private_or_loopback(address.ip()))
    {
        return Err(color_eyre::eyre::eyre!("URL resolves to a private host"));
    }
    Ok(reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        // Many CDNs/gateways (Wikimedia, Cloudflare-fronted IPFS gateways) reject UA-less requests.
        .user_agent(concat!("lazyxrp/", env!("CARGO_PKG_VERSION")))
        .no_proxy()
        .resolve_to_addrs(host, &addresses)
        .build()?)
}

/// Resolve a redirect `Location` against the current hop; an https resource must not
/// be handed to plain http (the body would travel unauthenticated and spoofable).
fn next_hop(current: &Url, location: &str) -> color_eyre::Result<Url> {
    let next = current.join(location)?;
    if !matches!(next.scheme(), "http" | "https") {
        return Err(color_eyre::eyre::eyre!(
            "redirect target scheme {} is unsupported",
            next.scheme()
        ));
    }
    if current.scheme() == "https" && next.scheme() != "https" {
        return Err(color_eyre::eyre::eyre!(
            "redirect downgrades https to {}",
            next.scheme()
        ));
    }
    Ok(next)
}

pub(super) fn is_private_or_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let o = ip.octets();
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_multicast()
                || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10 shared (CGNAT)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 IETF protocol
                || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15 benchmarking
                || o[0] >= 240 // 240.0.0.0/4 reserved
                || o[0] == 0 // 0.0.0.0/8 "this network"
        }
        IpAddr::V6(ip) => {
            let s = ip.segments();
            let low_v4 = || std::net::Ipv4Addr::from((u32::from(s[6]) << 16) | u32::from(s[7]));
            // IPv4 embedded in the low 32 bits: mapped (::ffff:0:0/96), deprecated
            // compatible (::/96, minus :: and ::1) and NAT64 (64:ff9b::/96).
            if ip.to_ipv4_mapped().is_some()
                || (s[..6] == [0; 6] && !ip.is_loopback() && !ip.is_unspecified())
                || s[..6] == [0x64, 0xff9b, 0, 0, 0, 0]
            {
                return is_private_or_loopback(IpAddr::V4(low_v4()));
            }
            // 6to4 (2002::/16) carries the IPv4 in segments 1–2.
            if s[0] == 0x2002 {
                let v4 = std::net::Ipv4Addr::from((u32::from(s[1]) << 16) | u32::from(s[2]));
                return is_private_or_loopback(IpAddr::V4(v4));
            }
            ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
                || (s[0] & 0xffc0) == 0xfec0 // fec0::/10 deprecated site-local
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_MAX_BYTES: usize = 4 * 1024 * 1024;

    /// TC-177: private / reserved literals refused
    #[test]
    fn rejects_private_and_reserved_ips() {
        for ip in [
            "10.0.0.1",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "0.0.0.0",
            "255.255.255.255",
            "::",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "100.64.0.1",
            "100.100.100.200",
            "192.0.0.8",
            "198.18.0.1",
            "240.0.0.1",
            "0.1.2.3",
            "::127.0.0.1",
            "::10.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::",
            "2002:a00:1::1",
            "fec0::1",
            "feff::1",
            "224.0.0.1",
            "ff02::1",
        ] {
            assert!(
                is_private_or_loopback(ip.parse().unwrap()),
                "unsafe IP: {ip}"
            );
        }
        assert!(!is_private_or_loopback("8.8.8.8".parse().unwrap()));
        assert!(!is_private_or_loopback("100.128.0.1".parse().unwrap()));
        assert!(!is_private_or_loopback("198.20.0.1".parse().unwrap()));
        assert!(!is_private_or_loopback("2606:4700::1111".parse().unwrap()));
        assert!(!is_private_or_loopback("64:ff9b::808:808".parse().unwrap()));
        assert!(!is_private_or_loopback("2002:808:808::".parse().unwrap()));
    }

    /// TC-237: a redirect may not downgrade https → http (absolute or scheme-relative
    /// stays https); http → https and same-scheme relative hops are allowed.
    #[test]
    fn next_hop_rejects_https_downgrade() {
        let https = Url::parse("https://a.example/x/1.json").unwrap();
        assert!(next_hop(&https, "http://b.example/img.png").is_err());
        assert_eq!(
            next_hop(&https, "//b.example/i").unwrap().as_str(),
            "https://b.example/i"
        );
        assert_eq!(
            next_hop(&https, "2.png").unwrap().as_str(),
            "https://a.example/x/2.png"
        );
        let http = Url::parse("http://a.example/").unwrap();
        assert_eq!(
            next_hop(&http, "https://b.example/").unwrap().scheme(),
            "https"
        );
        assert_eq!(
            next_hop(&http, "http://b.example/").unwrap().scheme(),
            "http"
        );
        assert!(next_hop(&http, "file:///etc/passwd").is_err());
        assert!(next_hop(&https, "ftp://b.example/img.png").is_err());
    }

    /// Serve one scripted HTTP response per accepted connection.
    async fn serve_scripted_responses(
        listener: tokio::net::TcpListener,
        respond: impl Fn(usize) -> Vec<u8> + Send + 'static,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for index in 0.. {
            let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept()).await
            else {
                return; // client stopped making requests
            };
            let mut request = [0_u8; 1024];
            let _ = stream.read(&mut request).await;
            if stream.write_all(&respond(index)).await.is_err() {
                break; // client hung up before the full body was read
            }
        }
    }

    /// A client factory that skips [`client_for_url`] (the loopback SSRF guard
    /// would reject the 127.0.0.1 mock before any request), while counting
    /// per-hop invocations to prove every redirect hop re-derives its client.
    fn mock_client_for(
        hops: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> impl for<'a> Fn(
        &'a Url,
    ) -> Pin<
        Box<dyn Future<Output = color_eyre::Result<reqwest::Client>> + Send + 'a>,
    > {
        move |_url: &_| {
            use std::sync::atomic::Ordering;
            hops.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Ok::<_, color_eyre::Report>(
                    reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .build()?,
                )
            })
        }
    }

    /// Same as [`mock_client_for`] but without per-hop instrumentation, for
    /// tests that only observe fetch outcomes.
    fn plain_client_for() -> impl for<'a> Fn(
        &'a Url,
    ) -> Pin<
        Box<dyn Future<Output = color_eyre::Result<reqwest::Client>> + Send + 'a>,
    > {
        move |_url: &_| {
            Box::pin(async {
                Ok::<_, color_eyre::Report>(
                    reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .build()?,
                )
            })
        }
    }

    fn plain_response(head: String, body: &[u8]) -> Vec<u8> {
        let mut response = head.into_bytes();
        response.extend_from_slice(body);
        response
    }

    /// Redirects are followed up to the limit; a redirect to loopback is refused by the real client
    /// factory.
    ///
    /// TC-146: a redirect chain is followed hop by hop, each hop gets a fresh
    /// client (per-hop `client_for_url` re-verification), and a chain longer
    /// than the limit fails with the redirect-limit error.
    ///
    /// TC-146: the SSRF guard runs on a redirect hop through the real `client_for_url`:
    /// a public-looking first hop that 302s to 127.0.0.1 is refused before any request.
    #[tokio::test]
    async fn fetch_resource_redirect_policy() {
        // fetch resource follows redirects until limit
        // Boundary first: 5 redirects then success is still accepted.
        {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(serve_scripted_responses(listener, |index| {
                if index < 5 {
                    plain_response(
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: /hop{index}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        ),
                        b"",
                    )
                } else {
                    plain_response(
                            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Type: image/png\r\nConnection: close\r\n\r\n".into(),
                            b"ok",
                        )
                }
            }));
            let hops = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let url = Url::parse(&format!("http://{address}/start.png")).unwrap();
            let fetched = fetch_via(url, TEST_MAX_BYTES, mock_client_for(hops.clone()))
                .await
                .expect("within limit");
            assert_eq!(fetched.bytes, b"ok");
            assert_eq!(fetched.content_type.as_deref(), Some("image/png"));
            assert_eq!(
                hops.load(std::sync::atomic::Ordering::SeqCst),
                6,
                "one fresh client per hop: 5 redirect hops + the final hop"
            );
            server.abort();
        }

        // One more redirect in the chain trips the limit.
        {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(serve_scripted_responses(listener, |index| {
                plain_response(
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: /hop{index}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                    b"",
                )
            }));
            let hops = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let url = Url::parse(&format!("http://{address}/start.png")).unwrap();
            let err = fetch_via(url, TEST_MAX_BYTES, mock_client_for(hops.clone()))
                .await
                .expect_err("redirect chain beyond the limit must fail");
            assert!(err.to_string().contains("redirect limit"), "{err}");
            assert_eq!(
                hops.load(std::sync::atomic::Ordering::SeqCst),
                6,
                "the client factory must run once per hop, including the rejected hop"
            );
            server.abort();
        }

        // redirect to loopback is refused by real client factory
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_scripted_responses(listener, |_| {
            plain_response(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
                b"",
            )
        }));
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let url = Url::parse(&format!("http://{address}/start.png")).unwrap();
        // Hop 0 uses a permissive client (the mock server is on loopback); every later hop
        // goes through the production guard.
        let err = fetch_via(url, TEST_MAX_BYTES, |url| {
            let first = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            Box::pin(async move {
                if first {
                    Ok(reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .build()?)
                } else {
                    client_for_url(url).await
                }
            })
        })
        .await
        .expect_err("redirect to loopback must be refused");
        assert!(err.to_string().contains("private host"), "{err}");
        server.abort();
    }

    /// Responses over 4 MiB are refused; a body of exactly the cap is accepted.
    ///
    /// TC-147: responses declaring more than 4 MiB (via Content-Length or via
    /// an over-long body without Content-Length) are refused.
    ///
    /// Exactly `TEST_MAX_BYTES` is accepted (the cap is exclusive of the boundary).
    #[tokio::test]
    async fn fetch_body_cap_boundary() {
        // resource rejects responses over 4mib
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_scripted_responses(listener, |index| match index {
            // Declared size already over the cap: reject before streaming.
            0 => plain_response(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: image/png\r\nConnection: close\r\n\r\n",
                    TEST_MAX_BYTES + 1
                ),
                b"",
            ),
            // Undeclared size: the streamed body itself trips the cap.
            _ => {
                let mut response =
                    b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nConnection: close\r\n\r\n"
                        .to_vec();
                response.resize(response.len() + TEST_MAX_BYTES + 1, b'x');
                response
            }
        }));

        let url = Url::parse(&format!("http://{address}/huge.png")).unwrap();
        let err = fetch_via(url.clone(), TEST_MAX_BYTES, plain_client_for())
            .await
            .expect_err("declared over-cap body must fail");
        assert!(err.to_string().contains("4 MiB"), "{err}");
        let err = fetch_via(url, TEST_MAX_BYTES, plain_client_for())
            .await
            .expect_err("streamed over-cap body must fail");
        assert!(err.to_string().contains("4 MiB"), "{err}");
        server.abort();

        // via accepts body of exactly the cap
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_scripted_responses(listener, |_| {
            plain_response(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {TEST_MAX_BYTES}\r\nConnection: close\r\n\r\n"
                ),
                &vec![b'x'; TEST_MAX_BYTES],
            )
        }));
        let url = Url::parse(&format!("http://{address}/max.png")).unwrap();
        let fetched = fetch_via(url, TEST_MAX_BYTES, plain_client_for())
            .await
            .expect("exactly the cap is accepted");
        assert_eq!(fetched.bytes.len(), TEST_MAX_BYTES);
        server.abort();
    }

    /// `client_for_url` refuses loopback hostnames and handles IPv6 literals.
    ///
    /// `localhost` resolves (offline) to loopback, so the DNS-resolving guard refuses it.
    ///
    /// TC-358: IPv6 literal NFT URIs
    /// IPv6 literals keep their brackets in `host_str`: a private one is refused as private (not
    /// a DNS failure) and a public one passes the guard without any lookup.
    #[tokio::test]
    async fn client_for_url_refuses_loopback_names_and_literals() {
        // refuses hostname resolving to loopback
        let url = Url::parse("http://localhost:80/x.png").unwrap();
        let err = client_for_url(&url).await.expect_err("localhost refused");
        assert!(err.to_string().contains("private host"), "{err}");

        // handles ipv6 literals
        for private in ["http://[::1]/x.png", "http://[fd00::1]/x.png"] {
            let err = client_for_url(&Url::parse(private).unwrap())
                .await
                .expect_err(private);
            assert!(err.to_string().contains("private host"), "{private}: {err}");
        }
        let public = Url::parse("http://[2606:4700:4700::1111]/x.png").unwrap();
        assert!(client_for_url(&public).await.is_ok());
    }
}
