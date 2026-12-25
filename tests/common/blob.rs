// A stand-in for an Azure blob container on a loopback port, so no test reaches the internet. It
// keeps the blobs in memory and answers Put Blob, Get Blob and Delete Blob the way the service
// does for the parts the API uses: it refuses a request whose query is not the configured SAS
// (403), and a Put Blob without the headers the service requires (400) or without a
// `Content-Length` that matches the body (411).

use std::{
    collections::{BTreeMap, HashMap},
    io::Cursor,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::DefaultBodyLimit,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::Response,
};
use image::{ImageFormat, Rgb, RgbImage};
use lumio_api::{PhotoConfig, PhotoContainerUrl, PhotoSas, PhotoStorage};
use tokio::{net::TcpListener, sync::Notify};

// A container SAS of the shape the API accepts. The signature is a marker the tests look for.
pub const SAS: &str =
    "sv=2023-11-03&sr=c&sp=racwd&se=2027-12-31T00%3A00%3A00Z&sig=Tm90QVJlYWxTaWc%3D";
pub const SAS_SIGNATURE: &str = "Tm90QVJlYWxTaWc";

const CONTAINER: &str = "photos";

// A picture with something in it, so it does not compress to nothing.
pub fn picture(width: u32, height: u32) -> RgbImage {
    RgbImage::from_fn(width, height, |x, y| {
        Rgb([(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8])
    })
}

pub fn encode(image: &RgbImage, format: ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

pub fn png(width: u32, height: u32) -> Vec<u8> {
    encode(&picture(width, height), ImageFormat::Png)
}

pub fn jpeg(width: u32, height: u32) -> Vec<u8> {
    encode(&picture(width, height), ImageFormat::Jpeg)
}

#[derive(Clone)]
pub struct Stored {
    pub content_type: String,
    pub cache_control: String,
    pub bytes: Vec<u8>,
}

// One request the stand-in got: the method and the whole query, which holds the SAS.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: Method,
    pub query: String,
}

// Holds the next Get Blob until the test lets it go, so a test can write while a job is reading.
pub struct Gate {
    arrived: Notify,
    release: Notify,
}

impl Gate {
    // Returns when a Get Blob is waiting at the gate.
    pub async fn arrived(&self) {
        self.arrived.notified().await;
    }

    pub fn release(&self) {
        self.release.notify_one();
    }
}

#[derive(Default)]
struct Blobs {
    stored: BTreeMap<String, Stored>,
    requests: Vec<Recorded>,
    // A status that answers every request of the method, in place of the work.
    failing: HashMap<Method, StatusCode>,
    // The same for the blobs whose name holds the text.
    failing_names: Vec<(Method, String, StatusCode)>,
    gate: Option<Arc<Gate>>,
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
            .with_state(blobs.clone())
            // A blob may be larger than the 2 MB that axum reads by default.
            .layer(DefaultBodyLimit::disable());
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

    pub fn get(&self, name: &str) -> Option<Stored> {
        self.blobs.lock().unwrap().stored.get(name).cloned()
    }

    // Answers every request of the method with the status, or with its work again for `None`.
    pub fn fail(&self, method: Method, status: Option<StatusCode>) {
        let mut blobs = self.blobs.lock().unwrap();
        match status {
            Some(status) => blobs.failing.insert(method, status),
            None => blobs.failing.remove(&method),
        };
    }

    pub fn fail_names(&self, method: Method, containing: &str, status: StatusCode) {
        self.blobs
            .lock()
            .unwrap()
            .failing_names
            .push((method, containing.to_owned(), status));
    }

    // Holds the next Get Blob, once.
    pub fn gate_next_get(&self) -> Arc<Gate> {
        let gate = Arc::new(Gate {
            arrived: Notify::new(),
            release: Notify::new(),
        });
        self.blobs.lock().unwrap().gate = Some(gate.clone());
        gate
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
    let gate = {
        let mut blobs = blobs.lock().unwrap();
        blobs.requests.push(Recorded {
            method: method.clone(),
            query: query.clone(),
        });
        if method == Method::GET {
            blobs.gate.take()
        } else {
            None
        }
    };
    // The lock is not held while the request waits.
    if let Some(gate) = gate {
        gate.arrived.notify_one();
        gate.release.notified().await;
    }
    let mut blobs = blobs.lock().unwrap();
    if query != SAS || name.is_empty() {
        return answer(StatusCode::FORBIDDEN);
    }
    if let Some(status) = blobs.failing.get(&method) {
        return answer(*status);
    }
    if let Some((_, _, status)) = blobs
        .failing_names
        .iter()
        .find(|(failing, text, _)| *failing == method && name.contains(text.as_str()))
    {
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
            if header("content-length") != body.len().to_string() {
                return answer(StatusCode::LENGTH_REQUIRED);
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
