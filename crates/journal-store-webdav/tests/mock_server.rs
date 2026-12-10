//! A tiny in-memory WebDAV server for the tests: just enough of PROPFIND,
//! GET, HEAD, PUT (with `If-Match` / `If-None-Match`), DELETE and MKCOL.
//! One request per connection (`Connection: close`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// The server's files and folders, by decoded path (`/dav/Journal/x.md`).
#[derive(Default)]
pub struct Store {
    pub files: BTreeMap<String, (Vec<u8>, u64)>,
    pub folders: BTreeSet<String>,
    next_tag: u64,
}

impl Store {
    /// Writes a file as another device would, giving it a new ETag.
    pub fn put(&mut self, path: &str, data: &[u8]) -> String {
        self.next_tag += 1;
        self.files.insert(path.to_owned(), (data.to_vec(), self.next_tag));
        format!("tag{}", self.next_tag)
    }

    pub fn text(&self, path: &str) -> Option<String> {
        self.files.get(path).map(|(d, _)| String::from_utf8_lossy(d).into_owned())
    }
}

/// A running server.
pub struct MockServer {
    pub store: Arc<Mutex<Store>>,
    pub address: String,
    task: JoinHandle<()>,
}

impl MockServer {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let store = Arc::new(Mutex::new(Store::default()));
        store.lock().unwrap().folders.insert("/dav".to_owned());
        let task = Self::accept(listener, store.clone());
        Self { store, address, task }
    }

    /// Answers again, on the same address and with the same files.
    pub async fn restart(&mut self) {
        let listener = TcpListener::bind(self.address.trim_start_matches("http://")).await.unwrap();
        self.task = Self::accept(listener, self.store.clone());
    }

    fn accept(listener: TcpListener, shared: Arc<Mutex<Store>>) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                let store = shared.clone();
                tokio::spawn(async move {
                    let _ = serve(stream, store).await;
                });
            }
        })
    }

    /// Stops answering: connections are refused from now on.
    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn decode(path: &str) -> String {
    journal_store::text::util::percent_decode_or_keep(path)
}

fn parent(path: &str) -> String {
    path.trim_end_matches('/').rsplit_once('/').map(|(p, _)| p.to_owned()).unwrap_or_default()
}

async fn serve(mut stream: TcpStream, store: Arc<Mutex<Store>>) -> std::io::Result<()> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(i) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next().unwrap_or_default().split(' ');
    let method = request_line.next().unwrap_or_default().to_owned();
    let path = decode(request_line.next().unwrap_or_default());
    let headers: BTreeMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_owned()))
        .collect();
    let length: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = buffer[header_end..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }

    let (status, extra, payload) = answer(&method, &path, &headers, body, &mut store.lock().unwrap());
    let mut response = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n", payload.len());
    for (name, value) in extra {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    stream.write_all(response.as_bytes()).await?;
    stream.write_all(&payload).await?;
    stream.shutdown().await
}

fn answer(
    method: &str,
    path: &str,
    headers: &BTreeMap<String, String>,
    body: Vec<u8>,
    store: &mut Store,
) -> (&'static str, Vec<(&'static str, String)>, Vec<u8>) {
    let file_path = path.trim_end_matches('/').to_owned();
    match method {
        "MKCOL" => {
            if store.folders.contains(&file_path) {
                return ("405 Method Not Allowed", vec![], vec![]);
            }
            if !store.folders.contains(&parent(&file_path)) {
                return ("409 Conflict", vec![], vec![]);
            }
            store.folders.insert(file_path);
            ("201 Created", vec![], vec![])
        }
        "PROPFIND" => {
            let mut xml = String::from(r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:">"#);
            let entry = |href: &str, collection: bool, file: Option<&(Vec<u8>, u64)>| {
                let mut props = String::new();
                props.push_str(if collection { "<d:resourcetype><d:collection/></d:resourcetype>" } else { "<d:resourcetype/>" });
                if let Some((data, tag)) = file {
                    props.push_str(&format!(
                        "<d:getetag>\"tag{tag}\"</d:getetag><d:getcontentlength>{}</d:getcontentlength>",
                        data.len()
                    ));
                }
                let href = href.replace(' ', "%20");
                format!("<d:response><d:href>{href}</d:href><d:propstat><d:prop>{props}</d:prop></d:propstat></d:response>")
            };
            if let Some(file) = store.files.get(&file_path) {
                xml.push_str(&entry(&file_path, false, Some(file)));
            } else if store.folders.contains(&file_path) {
                xml.push_str(&entry(&format!("{file_path}/"), true, None));
                for folder in store.folders.iter().filter(|f| parent(f) == file_path) {
                    xml.push_str(&entry(&format!("{folder}/"), true, None));
                }
                for (name, file) in store.files.iter().filter(|(f, _)| parent(f) == file_path) {
                    xml.push_str(&entry(name, false, Some(file)));
                }
            } else {
                return ("404 Not Found", vec![], vec![]);
            }
            xml.push_str("</d:multistatus>");
            ("207 Multi-Status", vec![("Content-Type", "application/xml".to_owned())], xml.into_bytes())
        }
        "GET" | "HEAD" => match store.files.get(&file_path) {
            Some((data, tag)) => {
                let payload = if method == "GET" { data.clone() } else { vec![] };
                ("200 OK", vec![("ETag", format!("\"tag{tag}\""))], payload)
            }
            None => ("404 Not Found", vec![], vec![]),
        },
        "PUT" => {
            if !store.folders.contains(&parent(&file_path)) {
                return ("409 Conflict", vec![], vec![]);
            }
            let current = store.files.get(&file_path).map(|(_, t)| format!("\"tag{t}\""));
            if headers.get("if-none-match").is_some_and(|v| v == "*") && current.is_some() {
                return ("412 Precondition Failed", vec![], vec![]);
            }
            if let Some(expected) = headers.get("if-match") {
                if current.as_ref() != Some(expected) {
                    return ("412 Precondition Failed", vec![], vec![]);
                }
            }
            let tag = store.put(&file_path, &body);
            ("201 Created", vec![("ETag", format!("\"{tag}\""))], vec![])
        }
        "DELETE" => match store.files.remove(&file_path) {
            Some(_) => ("204 No Content", vec![], vec![]),
            None => ("404 Not Found", vec![], vec![]),
        },
        _ => ("405 Method Not Allowed", vec![], vec![]),
    }
}
