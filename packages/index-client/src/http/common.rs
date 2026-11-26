//! POST transport: `native::Client` (reqwest) or `browser::Client`
//! (gloo-net), picked by target. Both yield `(status, body)`.

#[cfg(target_arch = "wasm32")]
mod browser;
#[cfg(not(target_arch = "wasm32"))]
mod native;

#[cfg(target_arch = "wasm32")]
pub use browser::Client;
#[cfg(not(target_arch = "wasm32"))]
pub use native::Client;

/// Bare `host:port` defaults to plaintext http; an explicit
/// `http(s)://` URL is kept. Trailing slashes are dropped.
pub fn base_url(server: &str) -> String {
    let server = server.trim_end_matches('/');
    if server.starts_with("http://") || server.starts_with("https://") {
        server.to_string()
    } else {
        format!("http://{server}")
    }
}
