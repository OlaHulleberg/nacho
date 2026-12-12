use crate::host::{Host, HostError, encode};
use serde::{Serialize, de::DeserializeOwned};

const NS: &str = "boat_lifecycle";

pub(crate) async fn read<H: Host, T: DeserializeOwned>(
    host: &H,
    key: &str,
) -> Result<Option<T>, HostError> {
    crate::store::get(host, NS, key).await
}

pub(crate) async fn swap<H: Host, T: Serialize>(
    host: &H,
    key: &str,
    old: Option<&T>,
    new: &T,
) -> Result<bool, HostError> {
    let expected = old.map(encode).transpose()?;
    crate::store::compare_put(host, NS, key, expected, new).await
}
