//! Why a request to a local model did not produce a reply.

use std::fmt;
use std::time::Duration;

use crate::catalog::ServedModel;

/// Everything a model request, a server start or a download can fail with.
/// The messages are written for the person reading them in Attune.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelError {
    /// The model's files are not downloaded. Requests never download them;
    /// see `ModelServer::prewarm` and `catalog::ensure`.
    NotInstalled(ServedModel),
    /// Downloading or checking the model's files failed.
    Download(String),
    /// No `llama-server` was found to serve the built-in models.
    ServerMissing(String),
    /// `llama-server` could not start, exited while loading the model, or did
    /// not finish loading in time. `log` is the end of what it printed.
    ServerFailed { reason: String, log: String },
    /// `llama-server` exited while it was answering this request.
    ServerExited { log: String },
    /// The server was shut down (the app is quitting).
    Closed,
    /// The endpoint is not on this machine. Nothing is sent anywhere else.
    NotLoopback(String),
    /// Nothing answered at the endpoint.
    Unreachable(String),
    /// The server closed the connection before the reply was complete.
    Disconnected,
    /// The server sent nothing for this long.
    TimedOut(Duration),
    /// The caller cancelled the request.
    Cancelled,
    /// The server answered with an HTTP error.
    Http { status: u16, message: String },
    /// The reply was larger than the client accepts.
    TooLarge { limit: usize },
    /// The reply was not the HTTP, JSON or stream the API defines.
    Invalid(String),
    /// The model stopped at the token limit, so the reply is incomplete.
    CutOff,
    /// The model finished without writing a reply.
    Empty,
    /// The server ignored the reply's JSON schema (`response_format`), which
    /// every structured request relies on.
    SchemaIgnored(String),
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ModelError::NotInstalled(model) => write!(
                f,
                "Download {} before using the built-in model",
                model.display_name()
            ),
            ModelError::Download(reason) => write!(f, "The model download failed: {reason}"),
            ModelError::ServerMissing(reason) => f.write_str(reason),
            ModelError::ServerFailed { reason, log } => with_log(f, reason, log),
            ModelError::ServerExited { log } => {
                with_log(f, "llama-server exited while answering", log)
            }
            ModelError::Closed => f.write_str("The model server has been shut down"),
            ModelError::NotLoopback(url) => write!(
                f,
                "{url} is not on this machine; Attune sends model requests only to a server on this machine"
            ),
            ModelError::Unreachable(reason) => {
                write!(f, "Cannot reach the model server: {reason}")
            }
            ModelError::Disconnected => {
                f.write_str("The model server closed the connection before the reply was complete")
            }
            ModelError::TimedOut(limit) => write!(
                f,
                "The model server sent nothing for {} s",
                limit.as_secs_f64().round()
            ),
            ModelError::Cancelled => f.write_str("The model request was cancelled"),
            ModelError::Http { status, message } => {
                write!(f, "The model server returned HTTP {status}: {message}")
            }
            ModelError::TooLarge { limit } => write!(
                f,
                "The model server's reply was larger than {} MiB",
                limit / (1024 * 1024)
            ),
            ModelError::Invalid(reason) => {
                write!(f, "The model server's reply was not valid: {reason}")
            }
            ModelError::CutOff => f.write_str(
                "The model's reply was cut off at its token limit; raise the request's max tokens",
            ),
            ModelError::Empty => f.write_str("The model finished without writing a reply"),
            ModelError::SchemaIgnored(reply) => write!(
                f,
                "The model server ignores the reply schema: asked for {{\"attune_check\":\"7f3c\"}} and got {reply}. Use a server that enforces response_format, such as llama-server"
            ),
        }
    }
}

fn with_log(f: &mut fmt::Formatter<'_>, reason: &str, log: &str) -> fmt::Result {
    let log = log.trim();
    if log.is_empty() {
        f.write_str(reason)
    } else {
        write!(f, "{reason}; it said: {log}")
    }
}

impl std::error::Error for ModelError {}
