use std::io::Cursor;

use image::{
    DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits, Rgb, RgbImage, Rgba,
    codecs::jpeg::JpegEncoder, metadata::Orientation,
};

/// The widths of the thumbnails, smallest first. A till shows the 160 and the web back office the
/// 320.
pub(crate) const THUMBNAIL_WIDTHS: [u32; 2] = [160, 320];

// A decode needs the whole image in memory next to PostgreSQL on the VM. 16 megapixels cover a
// 12 megapixel phone photo. A progressive JPEG keeps coefficient buffers of about twice the output
// next to it, so a larger limit could pass 300 MB.
const MAX_SIDE: u32 = 8000;
const MAX_PIXELS: u64 = 16_777_216;
const MAX_DECODED_BYTES: u64 = 96 * 1024 * 1024;
const MAX_ALLOC: u64 = 128 * 1024 * 1024;

/// The largest file an upload may be. A larger body is refused before it is looked at.
pub(crate) const MAX_FILE_BYTES: usize = 5 * 1024 * 1024;

const JPEG_QUALITY: u8 = 80;

/// The three formats an upload may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PhotoFormat {
    Jpeg,
    Png,
    Webp,
}

impl PhotoFormat {
    /// The format that names `essence`, a media type in lower case with no parameters.
    pub(crate) fn from_content_type(essence: &str) -> Option<Self> {
        [Self::Jpeg, Self::Png, Self::Webp]
            .into_iter()
            .find(|format| format.content_type() == essence)
    }

    pub(crate) fn content_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Webp => "image/webp",
        }
    }

    // The signature of the bytes, which is what the file is, whatever the client called it.
    fn sniff(bytes: &[u8]) -> Option<Self> {
        match image::guess_format(bytes).ok()? {
            ImageFormat::Jpeg => Some(Self::Jpeg),
            ImageFormat::Png => Some(Self::Png),
            ImageFormat::WebP => Some(Self::Webp),
            _ => None,
        }
    }

    pub(super) fn image_format(self) -> ImageFormat {
        match self {
            Self::Jpeg => ImageFormat::Jpeg,
            Self::Png => ImageFormat::Png,
            Self::Webp => ImageFormat::WebP,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InspectError {
    /// The bytes are not a JPEG, PNG or WebP image whose header can be read.
    Unreadable,
    /// The image is larger than the API decodes.
    TooLarge,
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    limits
}

pub(super) fn decoder(
    bytes: &[u8],
    format: PhotoFormat,
) -> Result<impl ImageDecoder + '_, ImageError> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format.image_format());
    reader.limits(limits());
    reader.into_decoder()
}

// The side limits are in `limits()`, which `into_decoder` applies to the header of all three
// formats, so only what a side limit cannot say is checked here.
fn within_bounds(decoder: &impl ImageDecoder) -> bool {
    let (width, height) = decoder.dimensions();
    u64::from(width) * u64::from(height) <= MAX_PIXELS && decoder.total_bytes() <= MAX_DECODED_BYTES
}

/// Reads the signature and the header, without decoding a pixel, and refuses what the thumbnail
/// job would not decode. The format returned is that of the bytes, which may differ from the one
/// the client declared.
pub(crate) fn inspect(bytes: &[u8]) -> Result<PhotoFormat, InspectError> {
    let format = PhotoFormat::sniff(bytes).ok_or(InspectError::Unreadable)?;
    let decoder = decoder(bytes, format).map_err(|error| match error {
        ImageError::Limits(_) => InspectError::TooLarge,
        _ => InspectError::Unreadable,
    })?;
    if within_bounds(&decoder) {
        Ok(format)
    } else {
        Err(InspectError::TooLarge)
    }
}

/// The size of the thumbnail of target `target` for an image of `width` by `height` after its
/// orientation is applied: the width is the target, or the width of the image when that is
/// smaller, so a photo is never enlarged, and the height keeps the proportions. The job and every
/// reader work it out from the stored size, so no thumbnail size is stored.
pub(crate) fn thumbnail_size(target: u32, width: u32, height: u32) -> (u32, u32) {
    let thumbnail_width = target.min(width);
    // Rounded half up, and never 0.
    let numerator = 2 * u64::from(height) * u64::from(thumbnail_width) + u64::from(width);
    let thumbnail_height = (numerator / (2 * u64::from(width))).max(1);
    (thumbnail_width, thumbnail_height as u32)
}

/// A thumbnail as a JPEG file, for the target width it is named after.
pub(crate) struct ThumbnailFile {
    pub(crate) target: u32,
    pub(crate) jpeg: Vec<u8>,
}

/// The size of the photo as people see it, and a thumbnail of each width.
pub(crate) struct MadeThumbnails {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) files: Vec<ThumbnailFile>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum MakeError {
    #[error("the image is larger than the API decodes")]
    TooLarge,
    #[error("the image cannot be decoded: {0}")]
    Image(#[from] ImageError),
}

// An orientation of 90 or 270 degrees turns the image on its side.
fn swaps_sides(orientation: Orientation) -> bool {
    matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// Decodes the image and makes its thumbnails. It holds the decoded image, so a caller runs it
/// where blocking is allowed.
pub(crate) fn make_thumbnails(
    bytes: &[u8],
    format: PhotoFormat,
) -> Result<MadeThumbnails, MakeError> {
    let mut decoder = decoder(bytes, format)?;
    if !within_bounds(&decoder) {
        return Err(MakeError::TooLarge);
    }
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    // Shrinking averages the colors without their alpha, so what is stored behind a transparent
    // pixel, often black, would darken the edge of a cut-out.
    if let DynamicImage::ImageRgba8(rgba) = &mut image {
        rgba.pixels_mut()
            .for_each(|pixel| *pixel = over_white(*pixel));
    }
    let (width, height) = if swaps_sides(orientation) {
        (image.height(), image.width())
    } else {
        (image.width(), image.height())
    };
    let mut files = Vec::with_capacity(THUMBNAIL_WIDTHS.len());
    for target in THUMBNAIL_WIDTHS {
        let (thumbnail_width, thumbnail_height) = thumbnail_size(target, width, height);
        // Shrinking before turning keeps one full-size buffer in memory instead of two.
        let (resize_width, resize_height) = if swaps_sides(orientation) {
            (thumbnail_height, thumbnail_width)
        } else {
            (thumbnail_width, thumbnail_height)
        };
        let mut thumbnail = image.thumbnail_exact(resize_width, resize_height);
        thumbnail.apply_orientation(orientation);
        files.push(ThumbnailFile {
            target,
            jpeg: encode_jpeg(&thumbnail)?,
        });
    }
    Ok(MadeThumbnails {
        width,
        height,
        files,
    })
}

fn encode_jpeg(image: &DynamicImage) -> Result<Vec<u8>, ImageError> {
    let rgb = if image.color().has_alpha() {
        flatten_on_white(image)
    } else {
        image.to_rgb8()
    };
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY).encode_image(&rgb)?;
    Ok(jpeg)
}

// JPEG has no transparency, and a transparent pixel would otherwise come out black.
fn over_white(source: Rgba<u8>) -> Rgba<u8> {
    let alpha = u32::from(source[3]);
    let blend = |channel: u8| {
        let blended = u32::from(channel) * alpha + 255 * (255 - alpha);
        ((blended + 127) / 255) as u8
    };
    Rgba([blend(source[0]), blend(source[1]), blend(source[2]), 255])
}

fn flatten_on_white(image: &DynamicImage) -> RgbImage {
    let rgba = image.to_rgba8();
    let mut rgb = RgbImage::new(rgba.width(), rgba.height());
    for (source, target) in rgba.pixels().zip(rgb.pixels_mut()) {
        let [red, green, blue, _] = over_white(*source).0;
        *target = Rgb([red, green, blue]);
    }
    rgb
}

#[cfg(test)]
mod tests {
    use image::{ImageEncoder, RgbaImage, codecs::png::PngEncoder};

    use super::*;

    // A little-endian TIFF header with one Orientation entry, as the `eXIf` chunk of a PNG holds it.
    fn exif_orientation(value: u8) -> Vec<u8> {
        let mut exif = b"II*\0\x08\0\0\0\x01\0".to_vec();
        exif.extend_from_slice(&[0x12, 0x01, 0x03, 0, 0x01, 0, 0, 0, value, 0, 0, 0]);
        exif.extend_from_slice(&[0, 0, 0, 0]);
        exif
    }

    fn png(image: &DynamicImage, exif: Option<Vec<u8>>) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = PngEncoder::new(&mut bytes);
        if let Some(exif) = exif {
            encoder.set_exif_metadata(exif).unwrap();
        }
        encoder
            .write_image(
                image.as_bytes(),
                image.width(),
                image.height(),
                image.color().into(),
            )
            .unwrap();
        bytes
    }

    fn solid(width: u32, height: u32, color: [u8; 3]) -> DynamicImage {
        DynamicImage::ImageRgb8(RgbImage::from_pixel(width, height, Rgb(color)))
    }

    fn decoded(jpeg: &[u8]) -> RgbImage {
        image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8()
    }

    #[test]
    fn a_thumbnail_keeps_the_proportions_and_never_enlarges() {
        assert_eq!(thumbnail_size(160, 400, 200), (160, 80));
        assert_eq!(thumbnail_size(320, 400, 200), (320, 160));
        assert_eq!(thumbnail_size(160, 100, 50), (100, 50));
        assert_eq!(thumbnail_size(320, 100, 50), (100, 50));
        assert_eq!(thumbnail_size(160, 161, 100), (160, 99));
        // A very flat image still has a row.
        assert_eq!(thumbnail_size(160, 8000, 1), (160, 1));
        assert_eq!(thumbnail_size(160, 3, 7), (3, 7));
    }

    #[test]
    fn two_thumbnails_come_out_at_the_computed_sizes() {
        let made = make_thumbnails(
            &png(&solid(400, 200, [200, 30, 30]), None),
            PhotoFormat::Png,
        )
        .unwrap();
        assert_eq!((made.width, made.height), (400, 200));
        let sizes: Vec<(u32, u32)> = made
            .files
            .iter()
            .map(|file| decoded(&file.jpeg).dimensions())
            .collect();
        assert_eq!(sizes, [(160, 80), (320, 160)]);
        assert_eq!(
            made.files
                .iter()
                .map(|file| file.target)
                .collect::<Vec<_>>(),
            THUMBNAIL_WIDTHS
        );
    }

    #[test]
    fn a_small_image_is_not_enlarged() {
        let made =
            make_thumbnails(&png(&solid(100, 50, [10, 10, 200]), None), PhotoFormat::Png).unwrap();
        for file in &made.files {
            assert_eq!(decoded(&file.jpeg).dimensions(), (100, 50));
        }
    }

    #[test]
    fn an_exif_orientation_turns_the_thumbnail_and_the_size_the_job_reports() {
        // 300 wide and 100 high, red on the left and blue on the right. Orientation 6 turns it a
        // quarter clockwise, so the left becomes the top.
        let mut raw = RgbImage::new(300, 100);
        for (x, _, pixel) in raw.enumerate_pixels_mut() {
            *pixel = if x < 150 {
                Rgb([230, 20, 20])
            } else {
                Rgb([20, 20, 230])
            };
        }
        let bytes = png(&DynamicImage::ImageRgb8(raw), Some(exif_orientation(6)));
        let made = make_thumbnails(&bytes, PhotoFormat::Png).unwrap();
        assert_eq!((made.width, made.height), (100, 300));
        for file in &made.files {
            let thumbnail = decoded(&file.jpeg);
            assert_eq!(thumbnail.dimensions(), (100, 300));
            let top = thumbnail.get_pixel(50, 20);
            let bottom = thumbnail.get_pixel(50, 280);
            assert!(top[0] > 150 && top[2] < 100, "{top:?}");
            assert!(bottom[2] > 150 && bottom[0] < 100, "{bottom:?}");
        }
    }

    #[test]
    fn a_transparent_pixel_comes_out_white() {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(64, 64, Rgba([0, 0, 0, 0])));
        let made = make_thumbnails(&png(&image, None), PhotoFormat::Png).unwrap();
        let pixel = *decoded(&made.files[0].jpeg).get_pixel(10, 10);
        assert!(pixel.0.iter().all(|channel| *channel > 245), "{pixel:?}");
    }

    #[test]
    fn the_edge_of_a_white_cut_out_does_not_turn_grey() {
        let image = RgbaImage::from_fn(640, 64, |x, _| {
            Rgba(if x < 321 { [255; 4] } else { [0; 4] })
        });
        let made = make_thumbnails(
            &png(&DynamicImage::ImageRgba8(image), None),
            PhotoFormat::Png,
        )
        .unwrap();
        let thumbnail = decoded(&made.files[0].jpeg);
        for pixel in thumbnail.pixels() {
            assert!(pixel.0.iter().all(|channel| *channel > 245), "{pixel:?}");
        }
    }

    #[test]
    fn inspect_names_the_format_of_the_bytes_and_refuses_the_rest() {
        let bytes = png(&solid(40, 30, [1, 2, 3]), None);
        assert_eq!(inspect(&bytes).unwrap(), PhotoFormat::Png);
        assert_eq!(
            inspect(b"just some text").unwrap_err(),
            InspectError::Unreadable
        );
        assert_eq!(inspect(&[]).unwrap_err(), InspectError::Unreadable);
        // A GIF is an image, but not one the API takes.
        assert_eq!(
            inspect(b"GIF89a\x01\0\x01\0\0\0\0;").unwrap_err(),
            InspectError::Unreadable
        );
        // The signature of a PNG with nothing behind it.
        assert_eq!(inspect(&bytes[..12]).unwrap_err(), InspectError::Unreadable);
    }

    #[test]
    fn inspect_refuses_an_image_over_the_side_or_the_pixel_limit() {
        let long = png(&solid(20_000, 1, [1, 2, 3]), None);
        assert_eq!(inspect(&long).unwrap_err(), InspectError::TooLarge);
        let wide = png(&solid(5000, 3400, [128, 128, 128]), None);
        assert_eq!(inspect(&wide).unwrap_err(), InspectError::TooLarge);
        let largest = png(&solid(4096, 4096, [128, 128, 128]), None);
        assert_eq!(inspect(&largest).unwrap(), PhotoFormat::Png);
    }

    #[test]
    fn a_truncated_image_passes_inspect_and_fails_the_decode() {
        let bytes = png(&solid(300, 300, [9, 99, 199]), None);
        let cut = &bytes[..bytes.len() / 2];
        assert_eq!(inspect(cut).unwrap(), PhotoFormat::Png);
        assert!(matches!(
            make_thumbnails(cut, PhotoFormat::Png),
            Err(MakeError::Image(_))
        ));
    }
}
