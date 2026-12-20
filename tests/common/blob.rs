// A stand-in for an Azure blob container on a loopback port, so no test reaches the internet. It
// keeps the blobs in memory and answers Put Blob, Get Blob and Delete Blob the way the service
// does for the parts the API uses: it refuses a request whose query is not the configured SAS
// (403) and a Put Blob without the headers the service requires (400).

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::Response,
};
use lumio_api::{PhotoConfig, PhotoContainerUrl, PhotoSas, PhotoStorage};
use tokio::net::TcpListener;

// A container SAS of the shape the API accepts. The signature is a marker the tests look for.
pub const SAS: &str =
    "sv=2023-11-03&sr=c&sp=racwd&se=2027-12-31T00%3A00%3A00Z&sig=Tm90QVJlYWxTaWc%3D";
pub const SAS_SIGNATURE: &str = "Tm90QVJlYWxTaWc";

const CONTAINER: &str = "photos";

pub struct Stored {
    pub content_type: String,
    pub cache_control: String,
    pub bytes: Vec<u8>,
}

// One request the stand-in got: the blob name and the whole query, which holds the SAS.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: Method,
    pub name: String,
    pub query: String,
}

#[derive(Default)]
struct Blobs {
    stored: BTreeMap<String, Stored>,
    requests: Vec<Recorded>,
    // A status that answers every request of the method, in place of the work.
    failing: HashMap<Method, StatusCode>,
}

#[derive(Clone)]
pub struct BlobStandIn {
    blobs: Arc<Mutex<Blobs>>,
    pub container_url: String,
}

impl BlobStandIn {
    pub async fn start() -> Self {
        let blobs = Arc::new(Mutex::new(Blobs::default()));
        let router = Router::new()
            .fallback(blob_endpoint)
            .with_state(blobs.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let container_url = format!("http://{}/{CONTAINER}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self {
            blobs,
            container_url,
        }
    }

    pub fn storage(&self) -> PhotoStorage {
        PhotoStorage::new(PhotoConfig {
            container_url: PhotoContainerUrl::parse(&self.container_url).unwrap(),
            sas: PhotoSas::parse(SAS.to_owned()).unwrap(),
        })
        .unwrap()
    }

    // The names of the stored blobs, in order.
    pub fn names(&self) -> Vec<String> {
        self.blobs.lock().unwrap().stored.keys().cloned().collect()
    }

    pub fn names_ending(&self, suffix: &str) -> Vec<String> {
        self.names()
            .into_iter()
            .filter(|name| name.ends_with(suffix))
            .collect()
    }

    pub fn get(&self, name: &str) -> Option<Stored> {
        let blobs = self.blobs.lock().unwrap();
        blobs.stored.get(name).map(|stored| Stored {
            content_type: stored.content_type.clone(),
            cache_control: stored.cache_control.clone(),
            bytes: stored.bytes.clone(),
        })
    }

    pub fn put(&self, name: &str, content_type: &str, bytes: Vec<u8>) {
        self.blobs.lock().unwrap().stored.insert(
            name.to_owned(),
            Stored {
                content_type: content_type.to_owned(),
                cache_control: String::new(),
                bytes,
            },
        );
    }

    // Answers every request of the method with the status, or with its work again for `None`.
    pub fn fail(&self, method: Method, status: Option<StatusCode>) {
        let mut blobs = self.blobs.lock().unwrap();
        match status {
            Some(status) => blobs.failing.insert(method, status),
            None => blobs.failing.remove(&method),
        };
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.blobs.lock().unwrap().requests.clone()
    }

    pub fn count(&self, method: Method) -> usize {
        self.requests()
            .iter()
            .filter(|request| request.method == method)
            .count()
    }
}

fn answer(status: StatusCode) -> Response {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .unwrap()
}

async fn blob_endpoint(
    State(blobs): State<Arc<Mutex<Blobs>>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let name = uri
        .path()
        .strip_prefix(&format!("/{CONTAINER}/"))
        .unwrap_or_default()
        .to_owned();
    let query = uri.query().unwrap_or_default().to_owned();
    let mut blobs = blobs.lock().unwrap();
    blobs.requests.push(Recorded {
        method: method.clone(),
        name: name.clone(),
        query: query.clone(),
    });
    if query != SAS || name.is_empty() {
        return answer(StatusCode::FORBIDDEN);
    }
    if let Some(status) = blobs.failing.get(&method) {
        return answer(*status);
    }
    let header = |key: &str| {
        headers
            .get(key)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    match method {
        Method::PUT => {
            if header("x-ms-blob-type") != "BlockBlob" || header("x-ms-version").is_empty() {
                return answer(StatusCode::BAD_REQUEST);
            }
            blobs.stored.insert(
                name,
                Stored {
                    content_type: header("x-ms-blob-content-type"),
                    cache_control: header("x-ms-blob-cache-control"),
                    bytes: body.to_vec(),
                },
            );
            answer(StatusCode::CREATED)
        }
        Method::GET => match blobs.stored.get(&name) {
            Some(stored) => Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, &stored.content_type)
                .body(Body::from(stored.bytes.clone()))
                .unwrap(),
            None => answer(StatusCode::NOT_FOUND),
        },
        Method::DELETE => match blobs.stored.remove(&name) {
            Some(_) => answer(StatusCode::ACCEPTED),
            None => answer(StatusCode::NOT_FOUND),
        },
        _ => answer(StatusCode::METHOD_NOT_ALLOWED),
    }
}
