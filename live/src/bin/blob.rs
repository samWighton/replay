use anyhow::Result;
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    routing::get,
};
use replay_media::session::valid;
use std::{io::Write, path::PathBuf};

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
        _ => {
            eprintln!("object I/O: {e}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}
async fn read(State(root): State<PathBuf>, key: Key) -> Result<Vec<u8>, StatusCode> {
    tokio::fs::read(object(root, key)?).await.map_err(failure)
}
async fn put(State(root): State<PathBuf>, key: Key, body: Bytes) -> Result<(), StatusCode> {
    let path = object(root, key)?;
    tokio::task::spawn_blocking(move || {
        let parent = path.parent().unwrap();
        std::fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(&body)?;
        if path.ends_with("manifest") {
            temp.persist(path)?;
        } else {
            temp.persist_noclobber(path)?;
        }
        Ok::<_, std::io::Error>(())
    })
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
    let app = Router::new()
        .route("/replay/{id}/{track}/{key}", get(read).put(put))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .with_state(root);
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
