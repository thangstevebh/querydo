//! The bodies of the four `POST` requests, written only from these types. What the user typed goes
//! only into `filter`, once read as a JSON object.

use serde::Serialize;
use serde_json::value::RawValue;

#[derive(Serialize)]
pub(crate) struct Scroll<'a> {
    pub limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<&'a RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<&'a RawValue>,
    pub with_payload: bool,
    pub with_vector: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order_by: Option<OrderBy<'a>>,
}

#[derive(Serialize)]
pub(crate) struct OrderBy<'a> {
    pub key: &'a str,
    pub direction: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_from: Option<&'a RawValue>,
}

#[derive(Serialize)]
pub(crate) struct Count<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<&'a RawValue>,
    pub exact: bool,
}

#[derive(Serialize)]
pub(crate) struct Query<'a> {
    /// The id of the point whose vector is searched with.
    pub query: &'a RawValue,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub using: Option<&'a str>,
    pub limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<&'a RawValue>,
    pub params: Params,
    pub with_payload: bool,
    pub with_vector: bool,
}

#[derive(Serialize)]
pub(crate) struct Params {
    pub exact: bool,
}

/// A sample of points the server draws, each with its `limit` nearest among the sample.
#[derive(Serialize)]
pub(crate) struct Matrix<'a> {
    pub sample: usize,
    pub limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<&'a RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub using: Option<&'a str>,
}
