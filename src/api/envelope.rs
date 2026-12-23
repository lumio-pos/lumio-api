use serde::Serialize;
use utoipa::{
    ToSchema,
    openapi::{
        ObjectBuilder, Ref, Schema, Type,
        schema::{AllOfBuilder, ArrayBuilder, OneOfBuilder, SchemaType},
    },
};

use super::error::ErrorDetail;

// Braced, not a unit struct: serde writes a unit struct as null, and `meta` is always an object.
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Meta {
    // Only the 429 of a spent budget sends it, so every other body keeps `meta` empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) retry_after_seconds: Option<u64>,
    // Only a list that pages by offset sends these three.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) page: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) page_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) total: Option<u64>,
    // Only a list that pages by cursor sends these two. The last page has no `next_cursor`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) has_more: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) next_cursor: Option<String>,
}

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
            meta: Meta::default(),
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
            "Metadata about the response. An empty object unless a field below says otherwise.",
        ))
        .property(
            "page",
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .minimum(Some(1))
                .description(Some(
                    "Only on a list that pages by offset. The page returned, counted from 1.",
                ))
                .examples([1]),
        )
        .property(
            "pageSize",
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .minimum(Some(1))
                .maximum(Some(200))
                .description(Some(
                    "Only on a list that pages by offset. The most rows a page holds.",
                ))
                .examples([50]),
        )
        .property(
            "total",
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .minimum(Some(0))
                .description(Some(
                    "Only on a list that pages by offset. How many rows match, over all pages.",
                ))
                .examples([3]),
        )
        .property(
            "hasMore",
            ObjectBuilder::new()
                .schema_type(Type::Boolean)
                .description(Some(
                    "Only on a list that pages by cursor. True when rows follow the page.",
                ))
                .examples([true]),
        )
        .property(
            "nextCursor",
            ObjectBuilder::new()
                .schema_type(Type::String)
                .min_length(Some(1))
                .description(Some(
                    "Only on a list that pages by cursor, and only when `hasMore` is true. Send it unchanged as `cursor` to get the next page. Its text has no meaning for the client.",
                ))
                .examples(["1797674400000000~0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb0"]),
        )
        .property(
            "retryAfterSeconds",
            ObjectBuilder::new()
                .schema_type(Type::Integer)
                .minimum(Some(1))
                .description(Some(
                    "Only on a `429` that says a budget is spent (`E-100007`). Whole seconds to wait before the same request can pass. The `Retry-After` header holds the same number.",
                ))
                .examples([30]),
        )
        .examples([serde_json::json!({})])
        .into()
}

// The envelope of a success that returns one result: the five fields every body has.
// `$schema` describes the `result` property: a reference to the schema of the result, with the
// description and example that a bare reference cannot carry.
macro_rules! success_body {
    ($vis:vis $name:ident, $doc:literal, $result:ty, $schema:expr) => {
        #[doc = $doc]
        #[derive(::serde::Serialize, ::utoipa::ToSchema)]
        $vis struct $name {
            #[schema(schema_with = $crate::api::envelope::success_true)]
            success: bool,
            /// Explanation in English for developers. Not meant to be shown to end users.
            #[schema(min_length = 1, examples("OK."))]
            message: &'static str,
            #[schema(schema_with = $crate::api::envelope::meta)]
            meta: $crate::api::envelope::Meta,
            #[schema(schema_with = $crate::api::envelope::no_errors)]
            errors: [$crate::api::error::ErrorDetail; 0],
            #[schema(schema_with = $name::result_schema)]
            result: $result,
        }

        impl $name {
            $vis fn new(result: $result, meta: $crate::api::envelope::Meta) -> Self {
                Self {
                    success: true,
                    message: "OK.",
                    meta,
                    errors: [],
                    result,
                }
            }

            fn result_schema() -> ::utoipa::openapi::Schema {
                $schema
            }
        }
    };
}
pub(super) use success_body;

/// The `result` of a body that returns one object of the schema `name`.
pub(super) fn object_result(
    name: impl Into<String>,
    description: &str,
    example: serde_json::Value,
) -> Schema {
    AllOfBuilder::new()
        .item(Ref::from_schema_name(name))
        .schema_type(Type::Object)
        .description(Some(description))
        .examples([example])
        .into()
}

/// A field that holds a value of the schema `name` or null.
pub(super) fn nullable_result(
    name: impl Into<String>,
    description: &str,
    example: serde_json::Value,
) -> Schema {
    OneOfBuilder::new()
        .item(ObjectBuilder::new().schema_type(Type::Null))
        .item(Ref::from_schema_name(name))
        .description(Some(description))
        .examples([example])
        .into()
}

/// The `result` of a body that returns an array of objects of the schema `name`.
pub(super) fn array_result(
    name: impl Into<String>,
    description: &str,
    example: serde_json::Value,
) -> Schema {
    ArrayBuilder::new()
        .items(Ref::from_schema_name(name))
        .description(Some(description))
        .examples([example])
        .into()
}

/// `array_result` for a list that the API refuses above `max_items`, so a client can check the
/// limit before it sends.
pub(super) fn capped_array_result(
    name: impl Into<String>,
    description: &str,
    example: serde_json::Value,
    max_items: usize,
) -> Schema {
    ArrayBuilder::new()
        .items(Ref::from_schema_name(name))
        .max_items(Some(max_items))
        .description(Some(description))
        .examples([example])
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
        .schema_type(SchemaType::from_iter([Type::Object, Type::Null]))
        .description(Some("Always `null`: this response returns no data."))
        .examples([serde_json::Value::Null])
        .into()
}
