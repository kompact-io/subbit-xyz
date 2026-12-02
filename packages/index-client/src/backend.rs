use crate::Result;
use subbit_index_dto_http::{SearchChannelsRequest, SearchChannelsResponse};

#[allow(async_fn_in_trait)]
pub trait Backend {
    async fn search_channels(
        &mut self,
        req: SearchChannelsRequest,
    ) -> Result<SearchChannelsResponse>;
}
