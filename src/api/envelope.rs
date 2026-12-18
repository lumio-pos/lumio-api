use serde::Serialize;
use utoipa::{
    ToSchema,
    openapi::{ObjectBuilder, Ref, Schema, Type, schema::ArrayBuilder},
};

use super::error::ErrorDetail;

// Braced, not a unit struct: serde writes a unit struct as null, and `meta` is always an object.
#[derive(Serialize)]
pub(super) struct Meta {}

/// Body of a successful response that returns no data.
#[derive(Serialize, ToSchema)]
pub(super) struct EmptySuccessBody {
    #[schema(schema_with = success_true)]
    success: bool,
    /// Explanation in English for developers. Not meant to be shown to end users.
    #[schema(min_length = 1, examples("OK."))]
    message: &'static str,
    #[schema(schema_with = meta)]
    meta: Meta,
    #[schema(schema_with = no_errors)]
    errors: [ErrorDetail; 0],
    #[schema(schema_with = no_result)]
    result: (),
}

impl EmptySuccessBody {
    // Also the documented example, so the document shows the body the handlers send.
    pub(super) fn ok() -> Self {
        Self {
            success: true,
            message: "OK.",
            meta: Meta {},
            errors: [],
            result: (),
        }
    }
}

pub(super) fn success_true() -> Schema {
    ObjectBuilder::new()
        .schema_type(Type::Boolean)
        .enum_values(Some([true]))
        .description(Some("Always `true` on a success response."))
        .examples([true])
        .into()
}

pub(super) fn success_false() -> Schema {
    ObjectBuilder::new()
        .schema_type(Type::Boolean)
        .enum_values(Some([false]))
        .description(Some("Always `false` on an error response."))
        .examples([false])
        .into()
}

pub(super) fn meta() -> Schema {
    ObjectBuilder::new()
        .schema_type(Type::Object)
        .description(Some(
            "Metadata about the response. No route sends any yet, so it is always an empty object.",
        ))
        .examples([serde_json::json!({})])
        .into()
}

pub(super) fn no_errors() -> Schema {
    ArrayBuilder::new()
        .items(Ref::from_schema_name(ErrorDetail::name()))
        .max_items(Some(0))
        .description(Some("Always empty on a success response."))
        .examples([serde_json::json!([])])
        .into()
}

pub(super) fn no_result() -> Schema {
    ObjectBuilder::new()
        .schema_type(Type::Null)
        .description(Some("Always `null`: this response returns no data."))
        .examples([serde_json::Value::Null])
        .into()
}
