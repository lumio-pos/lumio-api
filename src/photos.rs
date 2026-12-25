mod metadata;
mod storage;
mod thumbnails;

pub(crate) use metadata::strip_metadata;
pub use storage::{
    PhotoClientError, PhotoConfig, PhotoContainerUrl, PhotoSas, PhotoStorage, PhotoStorageError,
    PhotoUrls,
};
pub(crate) use storage::{blob_names, original_name, thumbnail_name};
pub(crate) use thumbnails::{
    InspectError, MAX_FILE_BYTES, MadeThumbnails, PhotoFormat, THUMBNAIL_WIDTHS, inspect,
    make_thumbnails, thumbnail_size,
};
