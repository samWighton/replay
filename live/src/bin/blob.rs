use anyhow::Result;
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    routing::get,
};
use replay_live::storage::Budget;
use replay_media::session::valid;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Clone)]
struct Store {
    root: PathBuf,
    budget: Arc<Mutex<Budget>>,
}

type Key = Path<(String, String, String)>;
fn object(root: PathBuf, Path((id, track, key)): Key) -> Result<PathBuf, StatusCode> {
    if !valid(&id)
        || !matches!(track.as_str(), "archive" | "proxy")
        || (key != "manifest" && key.parse::<u32>().is_err())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(root.join(id).join(track).join(key))
}
fn failure(e: std::io::Error) -> StatusCode {
    match e.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        std::io::ErrorKind::AlreadyExists => StatusCode::CONFLICT,
        std::io::ErrorKind::StorageFull => {
            eprintln!("object storage full: {e}");
            StatusCode::INSUFFICIENT_STORAGE
        }
        _ => {
            eprintln!("object I/O: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}
async fn read(State(store): State<Store>, key: Key) -> Result<Vec<u8>, StatusCode> {
    tokio::fs::read(object(store.root, key)?)
        .await
        .map_err(failure)
}
async fn put(State(store): State<Store>, key: Key, body: Bytes) -> Result<(), StatusCode> {
    let path = object(store.root, key)?;
    tokio::task::spawn_blocking(move || store.budget.lock().unwrap().put(&path, &body))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(failure)
}
#[tokio::main]
async fn main() -> Result<()> {
    let root = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .unwrap_or_else(|| "recordings".into()),
    );
    let budget = Arc::new(Mutex::new(Budget::open(&root)?));
    let app = Router::new()
        .route("/replay/{id}/{track}/{key}", get(read).put(put))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .with_state(Store { root, budget });
    let listener = tokio::net::TcpListener::bind((
        "127.0.0.1",
        std::env::var("REPLAY_PORT")
            .unwrap_or_else(|_| "9810".into())
            .parse::<u16>()?,
    ))
    .await?;
    eprintln!("Blob storage: {}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
