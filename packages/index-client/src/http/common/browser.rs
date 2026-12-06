use crate::{Error, Result};

#[derive(Clone)]
pub struct Client;

impl Client {
    pub fn new() -> Result<Self> {
        Ok(Self)
    }

    pub(crate) async fn post(
        &self,
        base: &str,
        path: &str,
        body: &[u8],
        content_type: &str,
    ) -> Result<(u16, Vec<u8>)> {
        let url = format!("{base}{path}");
        let request = gloo_net::http::Request::post(&url)
            .header("Content-Type", content_type)
            .header("Accept", content_type)
            .body(js_sys::Uint8Array::from(body))
            .map_err(|e| Error::Transport(format!("building request body: {e}")))?;
        let resp = request
            .send()
            .await
            .map_err(|e| Error::Transport(format!("POST {url}: {e}")))?;
        let status = resp.status();
        let body = resp
            .binary()
            .await
            .map_err(|e| Error::Transport(format!("reading response body: {e}")))?;
        Ok((status, body))
    }
}
