use std::{fmt, sync::Arc, time::Duration};

use axum::{body::Bytes, http::Uri};
use reqwest::{Client, StatusCode, redirect::Policy};
use sea_orm::prelude::Uuid;

use super::thumbnails::THUMBNAIL_WIDTHS;
use crate::mail::install_crypto_provider;

// One put of 5 MiB or one decode-sized get must not hold a job or a request for long.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

const SERVICE_VERSION: &str = "2023-11-03";

// A blob name is never reused, so what it holds never changes.
const CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

// What the SAS must allow: read for the thumbnail job, create and write for an upload, delete for
// the cleanup job.
const SAS_PERMISSIONS: [char; 4] = ['r', 'c', 'w', 'd'];

/// The URL of the blob container that holds the photos, such as
/// `https://account.blob.core.windows.net/photos`. Every photo URL starts with it, so the
/// container must allow anonymous read of its blobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhotoContainerUrl(Arc<str>);

impl PhotoContainerUrl {
    /// An http or https URL with a host and a path and nothing else. A trailing slash is dropped.
    pub fn parse(raw: &str) -> Option<Self> {
        let uri: Uri = raw.parse().ok()?;
        let scheme = uri
            .scheme_str()
            .filter(|scheme| ["http", "https"].contains(scheme))?;
        let authority = uri
            .authority()
            .filter(|authority| !authority.as_str().contains('@'))?;
        let path = uri.path().trim_end_matches('/');
        (uri.query().is_none() && !path.is_empty())
            .then(|| Self(Arc::from(format!("{scheme}://{authority}{path}"))))
    }

    pub fn is_https(&self) -> bool {
        self.0.starts_with("https://")
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The query string of a SAS token for the photo container. It has no `Display`, and `Debug` hides
/// it.
pub struct PhotoSas(String);

impl PhotoSas {
    /// A container SAS (`sr=c`) with a signature, whose permissions hold `r`, `c`, `w` and `d`.
    /// An account SAS (`srt=`) is refused: it would reach the other containers of the account too,
    /// such as the backups. The text has no leading `?`, no `#` (a URL would cut the token there) and is printable ASCII with no space.
    pub fn parse(raw: String) -> Option<Self> {
        if raw.is_empty()
            || raw.starts_with('?')
            || raw.contains('#')
            || !raw.chars().all(|c| c.is_ascii_graphic())
        {
            return None;
        }
        let (mut resource, mut permissions, mut signed) = (None, None, false);
        for pair in raw.split('&') {
            let (key, value) = pair.split_once('=')?;
            match key {
                "sr" => resource = Some(value),
                "sp" => permissions = Some(value),
                "sig" => signed = !value.is_empty(),
                "srt" => return None,
                _ => {}
            }
        }
        let allowed = permissions.is_some_and(|granted| {
            SAS_PERMISSIONS
                .iter()
                .all(|letter| granted.contains(*letter))
        });
        (resource == Some("c") && signed && allowed).then_some(Self(raw))
    }
}

impl fmt::Debug for PhotoSas {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PhotoSas(<hidden>)")
    }
}

/// Where the photos are stored and how the API signs its own requests.
#[derive(Debug)]
pub struct PhotoConfig {
    pub container_url: PhotoContainerUrl,
    pub sas: PhotoSas,
}

/// Why the storage client could not be built, such as an empty root store. reqwest's own text is
/// only "builder error", so this keeps the reason. The builder never holds the SAS.
#[derive(Debug, thiserror::Error)]
#[error("the photo storage client could not be built: {0}")]
pub struct PhotoClientError(String);

/// Why a call to the storage failed. It holds a status or a kind and never the `reqwest` error,
/// whose text names the URL, and the URL carries the SAS.
#[derive(Debug, thiserror::Error)]
pub enum PhotoStorageError {
    #[error("photo storage answered {0}")]
    Status(StatusCode),
    #[error("the blob does not exist")]
    NotFound,
    #[error("the blob is larger than the limit")]
    TooLarge,
    #[error("the request to photo storage timed out")]
    Timeout,
    #[error("the connection to photo storage failed")]
    Connect,
    #[error("the request to photo storage failed")]
    Request,
}

impl PhotoStorageError {
    fn from_request(error: &reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::Timeout
        } else if error.is_connect() {
            Self::Connect
        } else {
            Self::Request
        }
    }

    fn from_status(status: StatusCode) -> Self {
        // An expired or revoked token is the likely cause, and the one an operator can fix.
        if status == StatusCode::FORBIDDEN {
            tracing::error!("photo storage refused the request, check the SAS token");
        }
        Self::Status(status)
    }
}

/// The public URLs of photo blobs. They never carry the SAS.
#[derive(Clone, Debug)]
pub struct PhotoUrls(PhotoContainerUrl);

impl PhotoUrls {
    pub fn url(&self, name: &str) -> String {
        format!("{}/{name}", self.0.as_str())
    }
}

struct Inner {
    client: Client,
    container: PhotoContainerUrl,
    sas: PhotoSas,
}

/// The blob container of the item photos, reached with a SAS token.
#[derive(Clone)]
pub struct PhotoStorage(Arc<Inner>);

impl PhotoStorage {
    pub fn new(config: PhotoConfig) -> Result<Self, PhotoClientError> {
        install_crypto_provider();
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            // A redirect would send the SAS to wherever the answer points.
            .redirect(Policy::none())
            // The VM reaches the storage directly, so a proxy variable must not reroute the SAS.
            .no_proxy()
            .build()
            .map_err(|error| {
                PhotoClientError(
                    std::error::Error::source(&error)
                        .map_or_else(|| error.to_string(), ToString::to_string),
                )
            })?;
        Ok(Self(Arc::new(Inner {
            client,
            container: config.container_url,
            sas: config.sas,
        })))
    }

    pub fn urls(&self) -> PhotoUrls {
        PhotoUrls(self.0.container.clone())
    }

    // The URL of a request, with the SAS. It must not reach a log or an error.
    fn signed(&self, name: &str) -> String {
        format!("{}/{name}?{}", self.0.container.as_str(), self.0.sas.0)
    }

    /// Creates the blob. The name is never reused, so the blob is served as immutable.
    pub async fn put(
        &self,
        name: &str,
        content_type: &str,
        body: Bytes,
    ) -> Result<(), PhotoStorageError> {
        let response = self
            .0
            .client
            .put(self.signed(name))
            .header("x-ms-version", SERVICE_VERSION)
            .header("x-ms-blob-type", "BlockBlob")
            .header("x-ms-blob-content-type", content_type)
            .header("x-ms-blob-cache-control", CACHE_CONTROL)
            .body(body)
            .send()
            .await
            .map_err(|error| PhotoStorageError::from_request(&error))?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(PhotoStorageError::from_status(status))
        }
    }

    /// Reads the blob, refusing one over `max_bytes` before the rest of it is read.
    pub async fn get(&self, name: &str, max_bytes: usize) -> Result<Vec<u8>, PhotoStorageError> {
        let mut response = self
            .0
            .client
            .get(self.signed(name))
            .header("x-ms-version", SERVICE_VERSION)
            .send()
            .await
            .map_err(|error| PhotoStorageError::from_request(&error))?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Err(PhotoStorageError::NotFound);
        }
        if !status.is_success() {
            return Err(PhotoStorageError::from_status(status));
        }
        let max = max_bytes as u64;
        if response.content_length().is_some_and(|length| length > max) {
            return Err(PhotoStorageError::TooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| PhotoStorageError::from_request(&error))?
        {
            if (body.len() + chunk.len()) as u64 > max {
                return Err(PhotoStorageError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Deletes the blob. A blob that is gone already counts as deleted, so a repeat is safe.
    pub async fn delete(&self, name: &str) -> Result<(), PhotoStorageError> {
        let response = self
            .0
            .client
            .delete(self.signed(name))
            .header("x-ms-version", SERVICE_VERSION)
            .send()
            .await
            .map_err(|error| PhotoStorageError::from_request(&error))?;
        let status = response.status();
        if status.is_success() || status == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(PhotoStorageError::from_status(status))
        }
    }
}

// The names hold the tenant, so a later erasure of a tenant finds its blobs, and an upload id that
// the database made, so a name is never used twice. They hold no item id: a URL that leaks shows
// none.
pub(crate) fn original_name(tenant_id: Uuid, upload_id: Uuid) -> String {
    format!("{tenant_id}/{upload_id}/original")
}

pub(crate) fn thumbnail_name(tenant_id: Uuid, upload_id: Uuid, width: u32) -> String {
    format!("{tenant_id}/{upload_id}/{width}.jpg")
}

/// Every blob an upload can have made, whether or not its thumbnails were written.
pub(crate) fn blob_names(tenant_id: Uuid, upload_id: Uuid) -> Vec<String> {
    std::iter::once(original_name(tenant_id, upload_id))
        .chain(
            THUMBNAIL_WIDTHS
                .iter()
                .map(|width| thumbnail_name(tenant_id, upload_id, *width)),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAS: &str = "sv=2023-11-03&sr=c&sp=rcwd&se=2027-01-01T00%3A00%3A00Z&sig=c2lnbmF0dXJl";

    #[test]
    fn a_container_url_has_a_host_and_a_path_and_nothing_else() {
        let parsed =
            PhotoContainerUrl::parse("https://acct.blob.core.windows.net/photos/").unwrap();
        assert_eq!(parsed.as_str(), "https://acct.blob.core.windows.net/photos");
        assert!(parsed.is_https());
        let local =
            PhotoContainerUrl::parse("http://127.0.0.1:10000/devstoreaccount1/photos").unwrap();
        assert_eq!(
            local.as_str(),
            "http://127.0.0.1:10000/devstoreaccount1/photos"
        );
        assert!(!local.is_https());
        for bad in [
            "",
            "photos",
            "ftp://acct.blob.core.windows.net/photos",
            "https://acct.blob.core.windows.net",
            "https://acct.blob.core.windows.net/",
            "https://acct.blob.core.windows.net/photos?sv=1",
            "https://user:secret@acct.blob.core.windows.net/photos",
            "https://acct.blob.core.windows.net/pho tos",
        ] {
            assert!(PhotoContainerUrl::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_sas_is_a_container_token_that_can_read_create_write_and_delete() {
        assert!(PhotoSas::parse(SAS.to_owned()).is_some());
        assert!(PhotoSas::parse(SAS.replace("sp=rcwd", "sp=racwdl")).is_some());
        for bad in [
            String::new(),
            format!("?{SAS}"),
            format!("{SAS} "),
            "sr=c&sp=rcwd".to_owned(),
            "sr=c&sp=rcwd&sig=".to_owned(),
            SAS.replace("sr=c", "sr=b"),
            SAS.replace("sp=rcwd", "sp=rcw"),
            SAS.replace("sp=rcwd", "sp=rwd"),
            format!("{SAS}&srt=sco"),
            format!("{SAS}&loose"),
        ] {
            assert!(PhotoSas::parse(bad.clone()).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn debug_hides_the_sas() {
        let sas = PhotoSas::parse(SAS.to_owned()).unwrap();
        let config = PhotoConfig {
            container_url: PhotoContainerUrl::parse("https://acct.blob.core.windows.net/photos")
                .unwrap(),
            sas,
        };
        let text = format!("{config:?}");
        assert!(!text.contains("c2lnbmF0dXJl"), "{text}");
        assert!(!text.contains("sig="), "{text}");
    }

    #[test]
    fn a_blob_name_holds_the_tenant_and_the_upload_and_a_public_url_has_no_sas() {
        let tenant = Uuid::from_u128(1);
        let upload = Uuid::from_u128(2);
        assert_eq!(
            blob_names(tenant, upload),
            [
                format!("{tenant}/{upload}/original"),
                format!("{tenant}/{upload}/160.jpg"),
                format!("{tenant}/{upload}/320.jpg"),
            ]
        );
        let urls = PhotoUrls(
            PhotoContainerUrl::parse("https://acct.blob.core.windows.net/photos").unwrap(),
        );
        assert_eq!(
            urls.url(&original_name(tenant, upload)),
            format!("https://acct.blob.core.windows.net/photos/{tenant}/{upload}/original")
        );
    }
}
