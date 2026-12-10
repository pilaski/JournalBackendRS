//! A real WebDAV server for the tests: the `dav-server` crate serving a
//! temporary folder over HTTP on a local port.
//!
//! Testing against an independent implementation catches what a hand-written
//! mock would share with the client: how `PROPFIND` answers are shaped, how
//! paths are escaped, and how `If-Match` / `If-None-Match` are honoured.
//!
//! Paths in this helper are the server's URL paths (`/dav/Journal/x.md`);
//! the `/dav` prefix is stripped and the rest is a file under [`DavServer::root`].
//! "Another device" changes the server by writing those files directly.

use std::convert::Infallible;
use std::path::PathBuf;

use dav_server::{fakels::FakeLs, localfs::LocalFs, DavHandler};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};

/// A running server, stopped when dropped.
pub struct DavServer {
    /// `http://127.0.0.1:<port>`, without a trailing slash.
    pub address: String,
    /// The folder the server serves as `/dav`.
    pub root: tempfile::TempDir,
    handler: DavHandler,
    task: JoinHandle<()>,
}

impl DavServer {
    /// Starts a server on a free local port, serving an empty folder.
    pub async fn start() -> Self {
        let root = tempfile::tempdir().unwrap();
        let handler = DavHandler::builder()
            .filesystem(LocalFs::new(root.path(), false, false, false))
            .locksystem(FakeLs::new())
            .strip_prefix("/dav")
            .build_handler();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let task = Self::accept(listener, handler.clone());
        Self { address, root, handler, task }
    }

    /// Stops answering: the port is closed and open connections are cut,
    /// as when a server goes offline.
    pub fn stop(&self) {
        self.task.abort();
    }

    /// Answers again, on the same address and with the same files.
    pub async fn restart(&mut self) {
        // The aborted task may not have released the port yet.
        let address = self.address.trim_start_matches("http://").to_owned();
        let listener = loop {
            match TcpListener::bind(&address).await {
                Ok(listener) => break listener,
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
            }
        };
        self.task = Self::accept(listener, self.handler.clone());
    }

    /// Accepts connections until aborted. The connections live in a
    /// [`JoinSet`] owned by the task, so aborting it cuts them all.
    fn accept(listener: TcpListener, handler: DavHandler) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                let handler = handler.clone();
                connections.spawn(async move {
                    let service = service_fn(move |request| {
                        let handler = handler.clone();
                        async move { Ok::<_, Infallible>(handler.handle(request).await) }
                    });
                    // A cut connection is expected when a test stops the server.
                    let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
                });
                // Reap finished connections so the set does not grow.
                while connections.try_join_next().is_some() {}
            }
        })
    }

    /// The file behind a server path.
    pub fn file(&self, path: &str) -> PathBuf {
        let relative = path.strip_prefix("/dav/").expect("server paths start with /dav/");
        self.root.path().join(relative)
    }

    /// Writes a file as another device would.
    pub fn put(&self, path: &str, data: &[u8]) {
        let file = self.file(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, data).unwrap();
    }

    /// Removes a file as another device would.
    pub fn remove(&self, path: &str) {
        std::fs::remove_file(self.file(path)).unwrap();
    }

    /// The text of a file on the server, if there is one.
    pub fn text(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.file(path)).ok()
    }

    /// Whether the server has a folder at a path.
    pub fn has_folder(&self, path: &str) -> bool {
        self.file(path).is_dir()
    }
}

impl Drop for DavServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
