#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no simulator with udid {0}")]
    NoSuchDevice(String),
    #[error("simctl {args}: {status}: {output}")]
    Simctl {
        args: String,
        status: String,
        output: String,
    },
    #[error("simctl {args}: timed out after {seconds}s")]
    Timeout { args: String, seconds: u64 },
    #[error("{0}")]
    Other(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
