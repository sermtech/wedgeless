use wl_core::types::ErrorCode;

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("state.json: {0}")]
    Persist(#[from] crate::persist::PersistError),
    #[error("tls: {0}")]
    Tls(#[from] crate::tls::TlsError),
    #[error("library: {0}")]
    Library(#[from] crate::library::LibraryError),
    #[error("engine: {0}")]
    Engine(#[from] wl_audio::EngineError),
    #[error("refused: {0}")]
    Refused(ErrorCode),
}
