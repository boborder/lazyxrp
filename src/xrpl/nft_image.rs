use std::net::IpAddr;

use reqwest::Url;
use serde_json::Value;

use super::safe_http::{client_for_url, fetch_via, is_private_or_loopback};

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_METADATA_DEPTH: usize = 32;
const MAX_METADATA_NODES: usize = 10_000;

#[derive(Debug)]
pub(crate) struct NftImageBytes {
    pub bytes: Vec<u8>,
}

pub(crate) async fn fetch_nft_image(uri: &str) -> color_eyre::Result<NftImageBytes> {
    let (bytes, content_type) = fetch_resource(uri).await?;
    if content_type
        .as_deref()
        .is_some_and(|value| value.starts_with("image/"))
        || image::guess_format(&bytes).is_ok()
    {
        return Ok(NftImageBytes { bytes });
    }

    let metadata: Value = serde_json::from_slice(&bytes)
        .map_err(|_| color_eyre::eyre::eyre!("NFT URI is not an image or JSON metadata"))?;
    let image_uri = find_image_uri(&metadata)
        .ok_or_else(|| color_eyre::eyre::eyre!("NFT metadata has no image field"))?;
    let (bytes, content_type) = fetch_resource(&image_uri).await?;
    if !content_type
        .as_deref()
        .is_some_and(|value| value.starts_with("image/"))
        && image::guess_format(&bytes).is_err()
    {
        return Err(color_eyre::eyre::eyre!(
            "NFT image response is not a supported image"
        ));
    }
    Ok(NftImageBytes { bytes })
}

/// Public IPFS gateways, tried in order: a single one routinely answers 429/5xx or refuses
/// content it does not host.
const IPFS_GATEWAYS: [&str; 3] = [
    "https://ipfs.io/ipfs/",
    "https://gateway.pinata.cloud/ipfs/",
    "https://dweb.link/ipfs/",
];

/// Display form of an NFT URI: `ipfs://…` (and the other spellings `ipfs_path` accepts) become
/// the first public gateway URL so it can be opened in a browser; anything else is unchanged.
pub(crate) fn display_uri(uri: &str) -> String {
    match ipfs_path(uri) {
        Some(path) => format!("{}{path}", IPFS_GATEWAYS[0]),
        None => uri.trim().to_owned(),
    }
}

/// Gateway path (`<cid>[/sub/path][?query]`) of an IPFS reference. Accepts `ipfs://<cid>`,
/// the doubled `ipfs://ipfs/<cid>`, `/ipfs/<cid>` and a bare CID (`Qm…` / `baf…`); scheme is
/// case-insensitive. `None` for anything else.
fn ipfs_path(uri: &str) -> Option<&str> {
    let uri = uri.trim();
    let rest = if uri
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("ipfs://"))
    {
        &uri[7..]
    } else if let Some(rest) = uri.strip_prefix("/ipfs/") {
        rest
    } else if looks_like_cid(uri) {
        uri
    } else {
        return None;
    };
    let rest = rest.trim_start_matches('/');
    let rest = rest.strip_prefix("ipfs/").unwrap_or(rest);
    (!rest.is_empty()).then_some(rest)
}

/// CIDv0 (`Qm` + 44 base58) or CIDv1 base32 (`baf…`) as the first path segment.
fn looks_like_cid(uri: &str) -> bool {
    let cid = uri.split(['/', '?', '#']).next().unwrap_or("");
    let alnum = cid.bytes().all(|b| b.is_ascii_alphanumeric());
    alnum
        && ((cid.len() == 46 && cid.starts_with("Qm"))
            || (cid.len() >= 50
                && cid.starts_with("baf")
                && cid.bytes().all(|b| !b.is_ascii_uppercase())))
}

/// `data:<mime>;base64,<payload>` (self-contained on-chain metadata / images). Other `data:`
/// forms are refused.
fn decode_data_uri(uri: &str) -> color_eyre::Result<(Vec<u8>, Option<String>)> {
    use base64::Engine;
    let body = &uri[5..];
    let (meta, payload) = body
        .split_once(',')
        .ok_or_else(|| color_eyre::eyre::eyre!("data: URI has no payload"))?;
    let mime = meta
        .strip_suffix(";base64")
        .ok_or_else(|| color_eyre::eyre::eyre!("only base64 data: URIs are supported"))?;
    if payload.len() > MAX_RESPONSE_BYTES / 3 * 4 + 4 {
        return Err(color_eyre::eyre::eyre!(
            "data: URI exceeds {} MiB limit",
            MAX_RESPONSE_BYTES / (1024 * 1024)
        ));
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload.trim())
        .map_err(|_| color_eyre::eyre::eyre!("data: URI is not valid base64"))?;
    Ok((bytes, (!mime.is_empty()).then(|| mime.to_owned())))
}

async fn fetch_resource(uri: &str) -> color_eyre::Result<(Vec<u8>, Option<String>)> {
    let uri = uri.trim();
    if uri
        .get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("data:"))
    {
        return decode_data_uri(uri);
    }
    let candidates: Vec<String> = match ipfs_path(uri) {
        Some(path) => IPFS_GATEWAYS
            .iter()
            .map(|gateway| format!("{gateway}{path}"))
            .collect(),
        None => vec![uri.to_owned()],
    };
    let mut last_err = None;
    for candidate in candidates {
        match fetch_one(&candidate).await {
            Ok(found) => return Ok(found),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.expect("candidates is never empty"))
}

async fn fetch_one(uri: &str) -> color_eyre::Result<(Vec<u8>, Option<String>)> {
    let url = resolve_uri(uri)?;
    let fetched = fetch_via(url, MAX_RESPONSE_BYTES, |url| Box::pin(client_for_url(url))).await?;
    if !(200..300).contains(&fetched.status) {
        return Err(color_eyre::eyre::eyre!(
            "NFT resource returned HTTP {}",
            fetched.status
        ));
    }
    Ok((fetched.bytes, fetched.content_type))
}

fn resolve_uri(uri: &str) -> color_eyre::Result<Url> {
    let uri = uri.trim();
    let normalized = if let Some(path) = ipfs_path(uri) {
        format!("{}{path}", IPFS_GATEWAYS[0])
    } else if let Some(path) = uri.strip_prefix("ar://") {
        format!("https://arweave.net/{}", path.trim_start_matches('/'))
    } else {
        uri.to_owned()
    };
    let url = Url::parse(&normalized)
        .map_err(|_| color_eyre::eyre::eyre!("NFT URI is not a valid URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(color_eyre::eyre::eyre!(
            "NFT URI scheme is unsupported; use http, https, ipfs, or ar"
        ));
    }
    // url crate keeps brackets in host_str (e.g. "[::ffff:7f00:1]") — strip before parsing.
    let bare = url
        .host_str()
        .unwrap_or("")
        .trim_start_matches('[')
        .trim_end_matches(']');
    if !bare.is_empty()
        && (bare.eq_ignore_ascii_case("localhost")
            || bare.parse::<IpAddr>().is_ok_and(is_private_or_loopback))
    {
        return Err(color_eyre::eyre::eyre!("NFT URI points to a private host"));
    }
    Ok(url)
}

fn find_image_uri(value: &Value) -> Option<String> {
    fn visit(value: &Value, depth: usize, nodes: &mut usize) -> Option<String> {
        *nodes = nodes.saturating_add(1);
        if depth > MAX_METADATA_DEPTH || *nodes > MAX_METADATA_NODES {
            return None;
        }
        let object = value.as_object()?;
        for key in ["image", "image_url", "imageUrl"] {
            if let Some(uri) = object.get(key).and_then(Value::as_str)
                && !uri.trim().is_empty()
            {
                return Some(uri.to_owned());
            }
        }
        object
            .values()
            .find_map(|child| visit(child, depth + 1, nodes))
    }
    visit(value, 0, &mut 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NFT URIs: every IPFS spelling maps to one gateway path, ar:// resolves, data: URIs decode
    /// base64 only.
    ///
    /// TC-364: IPFS spellings normalize
    /// Real-world IPFS spellings (including the doubled `ipfs://ipfs/`) all reach the same
    /// gateway path.
    ///
    /// TC-364: display URI via public gateway
    ///
    /// TC-364: data URI base64 only
    #[test]
    fn nft_uri_resolution_and_display() {
        // ipfs spellings normalize to one gateway path
        let cid = "QmYwAPJzv5CZsnA625s3Xf2nemtYgPpHdWEz79ojWnPbdG";
        let v1 = "bafybeigdyrzt5sfp7udm7hu76uh7y26nf3efuylqabf3oclgtqy55fbzdi";
        for uri in [
            format!("ipfs://{cid}/1.png"),
            format!("IPFS://{cid}/1.png"),
            format!("ipfs://ipfs/{cid}/1.png"),
            format!("/ipfs/{cid}/1.png"),
            format!("{cid}/1.png"),
        ] {
            assert_eq!(
                ipfs_path(&uri),
                Some(format!("{cid}/1.png").as_str()),
                "{uri}"
            );
        }
        assert_eq!(ipfs_path(v1), Some(v1));
        assert_eq!(ipfs_path("ipfs://"), None);
        assert_eq!(ipfs_path("https://example.com/Qm"), None);
        assert_eq!(ipfs_path("QmShort"), None);
        assert_eq!(ipfs_path("ipfs://日本語"), Some("日本語"));

        // display uri converts ipfs to public gateway
        assert_eq!(
            display_uri("ipfs://QmYwAPJzv5CZsnA625s3Xf2nemtYgPpHdWEz79ojWnPbdG/1.json"),
            "https://ipfs.io/ipfs/QmYwAPJzv5CZsnA625s3Xf2nemtYgPpHdWEz79ojWnPbdG/1.json"
        );
        assert_eq!(
            display_uri("https://example.com/a.png"),
            "https://example.com/a.png"
        );

        // data uri decodes base64 only
        let (bytes, mime) = decode_data_uri("data:image/png;base64,aGk=").unwrap();
        assert_eq!(
            (bytes.as_slice(), mime.as_deref()),
            (b"hi".as_slice(), Some("image/png"))
        );
        assert!(decode_data_uri("data:image/svg+xml,<svg/>").is_err());
        assert!(decode_data_uri("data:image/png;base64,!!").is_err());
        assert!(decode_data_uri("data:nocomma").is_err());

        // resolves ipfs and ar uris
        assert_eq!(
            resolve_uri("ipfs://QmExample/image.png").unwrap().as_str(),
            "https://ipfs.io/ipfs/QmExample/image.png"
        );
        assert_eq!(
            resolve_uri("ar://abc123").unwrap().as_str(),
            "https://arweave.net/abc123"
        );
    }

    /// TC-177: private / reserved literals refused
    #[test]
    fn rejects_unsafe_or_unsupported_uris() {
        let err = |uri: &str| resolve_uri(uri).unwrap_err().to_string();
        assert!(err("file:///tmp/image.png").contains("scheme"));
        for uri in [
            "http://127.0.0.1/image.png",
            "http://localhost/image.png",
            "http://[::ffff:127.0.0.1]/image.png",
        ] {
            assert!(err(uri).contains("private host"), "{uri}");
        }
    }

    #[test]
    fn finds_common_metadata_image_fields() {
        let cases = [
            (
                serde_json::json!({"properties": {"image_url": "ipfs://QmExample/image.png"}}),
                Some("ipfs://QmExample/image.png"),
            ),
            (serde_json::json!({"image": "ar://a"}), Some("ar://a")),
            (
                serde_json::json!({"imageUrl": "https://x.example/i.png"}),
                Some("https://x.example/i.png"),
            ),
            // Blank values are skipped in favour of the next usable key.
            (
                serde_json::json!({"image": "  ", "image_url": "", "imageUrl": "ar://b"}),
                Some("ar://b"),
            ),
            (serde_json::json!({"image": "   "}), None),
        ];
        for (metadata, expected) in cases {
            assert_eq!(find_image_uri(&metadata).as_deref(), expected, "{metadata}");
        }
    }

    /// TC-100: NFT metadata traversal stops at depth limit
    #[test]
    fn metadata_search_stops_at_depth_limit() {
        let mut value = serde_json::json!({"image": "ipfs://too-deep"});
        for _ in 0..=MAX_METADATA_DEPTH {
            value = serde_json::json!({"nested": value});
        }
        assert!(find_image_uri(&value).is_none());
    }
}
