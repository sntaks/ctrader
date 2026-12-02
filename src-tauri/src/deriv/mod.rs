pub mod client;
pub mod errors;
pub mod limiter;
pub mod messages;
pub mod rest;

pub use client::{ClientConfig, ClientEvent, ClientHandle};
pub use errors::DerivError;
pub use rest::{Account, DerivConfig, RestClient};

/// rustls needs one process-wide crypto provider; safe to call more than once.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
