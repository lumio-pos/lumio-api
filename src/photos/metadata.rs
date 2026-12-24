// Takes the metadata out of an uploaded photo without decoding its pixels. A file is served on a
// public URL, and a phone writes the place of the photo and its own name into it, and may append a
// second image or a video. Only the parts a viewer needs are copied, so an unknown kind of
// metadata is dropped too. The bytes come from a client, so no length in them is trusted.
//
// A part that is cut off is copied as far as it goes when a viewer needs it, because the decoder
// accepts some cut off files and the thumbnail job is what finds them out.

use image::{ImageDecoder, ImageError, metadata::Orientation};

use super::thumbnails::{PhotoFormat, decoder};

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const PNG_KEPT: [&[u8; 4]; 13] = [
    b"IHDR", b"PLTE", b"IDAT", b"IEND", b"tRNS", b"gAMA", b"cHRM", b"sRGB", b"iCCP", b"sBIT",
    b"bKGD", b"pHYs", b"cICP",
];
const WEBP_KEPT: [&[u8; 4]; 7] = [
    b"VP8X", b"ICCP", b"ANIM", b"ANMF", b"ALPH", b"VP8 ", b"VP8L",
];
// The bits of the first byte of a `VP8X` chunk that say an `EXIF` or `XMP ` chunk follows.
const VP8X_EXIF: u8 = 0x08;
const VP8X_XMP: u8 = 0x04;

#[derive(Debug, thiserror::Error)]
pub(crate) enum StripError {
    #[error("the file is not laid out as its format says")]
    Layout,
    #[error("the orientation cannot be read: {0}")]
    Orientation(#[from] ImageError),
}

/// The file without its metadata. An orientation other than upright is kept, in an EXIF block that
/// holds nothing else.
pub(crate) fn strip_metadata(bytes: &[u8], format: PhotoFormat) -> Result<Vec<u8>, StripError> {
    let orientation = decoder(bytes, format)?.orientation()?;
    let exif = (orientation != Orientation::NoTransforms).then(|| orientation_tiff(orientation));
    match format {
        PhotoFormat::Jpeg => jpeg(bytes, exif.as_deref()),
        PhotoFormat::Png => png(bytes, exif.as_deref()),
        PhotoFormat::Webp => webp(bytes, exif.as_deref()),
    }
}

// A little-endian TIFF header and one directory with the Orientation entry, which is what EXIF is.
fn orientation_tiff(orientation: Orientation) -> Vec<u8> {
    let mut tiff = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
    // The value, the rest of its four bytes, and no next directory.
    tiff.extend_from_slice(&[orientation.to_exif(), 0, 0, 0, 0, 0, 0, 0]);
    tiff
}

// A JPEG file is a run of segments, each `FF`, a code and mostly a length, and after a start of
// scan the compressed data of that scan. Bytes that belong to no segment are dropped.
fn jpeg(bytes: &[u8], exif: Option<&[u8]>) -> Result<Vec<u8>, StripError> {
    let mut rest = bytes.strip_prefix(b"\xff\xd8").ok_or(StripError::Layout)?;
    let mut out = b"\xff\xd8".to_vec();
    while let Some(start) = rest.iter().position(|byte| *byte == 0xff) {
        rest = &rest[start..];
        // Any number of `FF` may stand before a code.
        let Some(code_at) = rest.iter().position(|byte| *byte != 0xff) else {
            break;
        };
        let code = rest[code_at];
        let after = &rest[code_at + 1..];
        match code {
            0x00 => rest = after,
            // End of image. What follows it is not part of the picture.
            0xd9 => {
                out.extend_from_slice(&[0xff, code]);
                break;
            }
            // Markers without a length.
            0x01 | 0xd0..=0xd8 => {
                out.extend_from_slice(&[0xff, code]);
                rest = after;
            }
            _ => {
                let Some(length) = after.first_chunk::<2>() else {
                    break;
                };
                let length = usize::from(u16::from_be_bytes(*length));
                if length < 2 {
                    return Err(StripError::Layout);
                }
                let (segment, next) = after.split_at(length.min(after.len()));
                if keeps_segment(code, segment.get(2..).unwrap_or_default()) {
                    out.extend_from_slice(&[0xff, code]);
                    out.extend_from_slice(segment);
                }
                rest = next;
                if code == 0xda {
                    let (scan, next) = rest.split_at(scan_length(rest));
                    out.extend_from_slice(scan);
                    rest = next;
                }
            }
        }
    }
    if let Some(tiff) = exif {
        insert_app1(&mut out, tiff);
    }
    Ok(out)
}

// Of the application segments only the ones that change how the picture looks: the JFIF header,
// the colour profile and the colour transform of Adobe. A comment is dropped too.
fn keeps_segment(code: u8, payload: &[u8]) -> bool {
    match code {
        0xe0 => payload.starts_with(b"JFIF\0"),
        0xe2 => payload.starts_with(b"ICC_PROFILE\0"),
        0xee => payload.starts_with(b"Adobe"),
        0xe1..=0xef | 0xfe => false,
        _ => true,
    }
}

// The compressed data ends before the next marker. In it `FF 00` is a data byte and `FF D0` to
// `FF D7` restart the decoder, and `FF FF` is fill.
fn scan_length(data: &[u8]) -> usize {
    data.windows(2)
        .position(|pair| pair[0] == 0xff && !matches!(pair[1], 0x00 | 0xd0..=0xd7 | 0xff))
        .unwrap_or(data.len())
}

// The JFIF header has to be the first segment, so the EXIF segment goes after it.
fn insert_app1(out: &mut Vec<u8>, tiff: &[u8]) {
    let at = match out.get(2..6) {
        Some([0xff, 0xe0, high, low]) => 4 + usize::from(u16::from_be_bytes([*high, *low])),
        _ => 2,
    };
    // The block of `orientation_tiff` is 26 bytes, far below what the length can hold.
    let mut segment = vec![0xff, 0xe1];
    segment.extend_from_slice(&(tiff.len() as u16 + 8).to_be_bytes());
    segment.extend_from_slice(b"Exif\0\0");
    segment.extend_from_slice(tiff);
    let at = at.min(out.len());
    out.splice(at..at, segment);
}

// A PNG file is a signature and chunks of a length, a type, the data and a checksum.
fn png(bytes: &[u8], mut exif: Option<&[u8]>) -> Result<Vec<u8>, StripError> {
    let mut rest = bytes
        .strip_prefix(PNG_SIGNATURE)
        .ok_or(StripError::Layout)?;
    let mut out = PNG_SIGNATURE.to_vec();
    while let Some(&[a, b, c, d, kind @ ..]) = rest.first_chunk::<8>() {
        let data = u32::from_be_bytes([a, b, c, d]) as usize;
        let (chunk, next) = rest.split_at(data.saturating_add(12).min(rest.len()));
        if PNG_KEPT.contains(&&kind) {
            // A decoder looks for the orientation before the image data only.
            if &kind == b"IDAT"
                && let Some(tiff) = exif.take()
            {
                push_png_chunk(&mut out, b"eXIf", tiff);
            }
            out.extend_from_slice(chunk);
            if &kind == b"IEND" {
                break;
            }
        }
        rest = next;
    }
    Ok(out)
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let checksum = crc32(&out[start..]);
    out.extend_from_slice(&checksum.to_be_bytes());
}

// The CRC-32 of PNG. Bit by bit, because it only ever runs over the few bytes of one chunk.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

// A WebP file is a `RIFF` header with the size of what follows, then chunks of a type, a length and
// the data, padded to an even length. `EXIF` comes after the image data and needs a `VP8X` chunk
// that announces it.
fn webp(bytes: &[u8], exif: Option<&[u8]>) -> Result<Vec<u8>, StripError> {
    let Some((&[b'R', b'I', b'F', b'F', a, b, c, d, b'W', b'E', b'B', b'P'], rest)) =
        bytes.split_first_chunk::<12>()
    else {
        return Err(StripError::Layout);
    };
    // The size counts the `WEBP` that is read above.
    let size = (u32::from_le_bytes([a, b, c, d]) as usize).saturating_sub(4);
    let mut rest = &rest[..size.min(rest.len())];
    let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
    let mut announced = false;
    while let Some(&[a, b, c, d, e, f, g, h]) = rest.first_chunk::<8>() {
        let kind = [a, b, c, d];
        let data = u32::from_le_bytes([e, f, g, h]) as usize;
        let (chunk, next) = rest.split_at(data.saturating_add(8).min(rest.len()));
        if WEBP_KEPT.contains(&&kind) {
            let start = out.len();
            out.extend_from_slice(chunk);
            if &kind == b"VP8X"
                && let Some(flags) = out.get_mut(start + 8)
            {
                *flags &= !(VP8X_EXIF | VP8X_XMP);
                if exif.is_some() {
                    *flags |= VP8X_EXIF;
                    announced = true;
                }
            }
            if chunk.len() % 2 == 1 {
                out.push(0);
            }
        }
        rest = next.get(data % 2..).unwrap_or_default();
    }
    if let Some(tiff) = exif.filter(|_| announced) {
        out.extend_from_slice(b"EXIF");
        out.extend_from_slice(&(tiff.len() as u32).to_le_bytes());
        out.extend_from_slice(tiff);
    }
    // At most the upload and the 34 bytes of the EXIF chunk.
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{
        ImageEncoder, ImageFormat, Rgb, RgbImage,
        codecs::{jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder},
    };
    use proptest::{collection::vec, prelude::*};

    use super::*;

    const MARKER: &[u8] = b"GPS -0.502106, 117.153709";
    const PROFILE: &[u8] = b"a colour profile";

    fn picture() -> RgbImage {
        RgbImage::from_fn(48, 16, |x, y| Rgb([(x * 5) as u8, (y * 15) as u8, 90]))
    }

    // An EXIF block with an orientation and the marker behind its directory.
    fn exif(orientation: u8) -> Vec<u8> {
        let mut tiff = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        tiff.extend_from_slice(&[orientation, 0, 0, 0, 0, 0, 0, 0]);
        tiff.extend_from_slice(MARKER);
        tiff
    }

    fn with_marker(prefix: &[u8]) -> Vec<u8> {
        [prefix, MARKER].concat()
    }

    fn segment(code: u8, payload: &[u8]) -> Vec<u8> {
        let mut segment = vec![0xff, code];
        segment.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
        segment.extend_from_slice(payload);
        segment
    }

    fn jpeg_file(orientation: u8) -> Vec<u8> {
        let mut plain = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut plain, 90);
        encoder.set_icc_profile(PROFILE.to_vec()).unwrap();
        encoder.encode_image(&picture()).unwrap();
        let metadata = [
            segment(0xe1, &[b"Exif\0\0".as_slice(), &exif(orientation)].concat()),
            segment(0xe1, &with_marker(b"http://ns.adobe.com/xap/1.0/\0")),
            segment(0xed, &with_marker(b"Photoshop 3.0\0")),
            segment(0xfe, MARKER),
        ]
        .concat();
        // After the JFIF header, and with a second image behind the end.
        let at = 4 + usize::from(u16::from_be_bytes([plain[4], plain[5]]));
        plain.splice(at..at, metadata);
        plain.extend(with_marker(b"\xff\xd8"));
        plain
    }

    fn png_file(orientation: u8) -> Vec<u8> {
        let mut plain = Vec::new();
        let mut encoder = PngEncoder::new(&mut plain);
        encoder.set_icc_profile(PROFILE.to_vec()).unwrap();
        let image = picture();
        encoder
            .write_image(&image, 48, 16, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut metadata = Vec::new();
        push_png_chunk(&mut metadata, b"eXIf", &exif(orientation));
        push_png_chunk(&mut metadata, b"iTXt", &with_marker(b"XML:com.adobe.xmp\0"));
        push_png_chunk(&mut metadata, b"tEXt", &with_marker(b"Comment\0"));
        // After the signature and `IHDR`.
        plain.splice(33..33, metadata);
        plain.extend_from_slice(MARKER);
        plain
    }

    fn webp_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut chunk = kind.to_vec();
        chunk.extend_from_slice(&(data.len() as u32).to_le_bytes());
        chunk.extend_from_slice(data);
        chunk.resize(chunk.len() + data.len() % 2, 0);
        chunk
    }

    fn webp_file(orientation: u8) -> Vec<u8> {
        let mut plain = Vec::new();
        WebPEncoder::new_lossless(&mut plain)
            .encode(&picture(), 48, 16, image::ExtendedColorType::Rgb8)
            .unwrap();
        let vp8x = [0x2c, 0, 0, 0, 47, 0, 0, 15, 0, 0];
        let chunks = [
            webp_chunk(b"VP8X", &vp8x),
            webp_chunk(b"ICCP", PROFILE),
            plain[12..].to_vec(),
            webp_chunk(b"EXIF", &exif(orientation)),
            webp_chunk(b"XMP ", MARKER),
            webp_chunk(b"junk", MARKER),
        ]
        .concat();
        let mut file = b"RIFF".to_vec();
        file.extend_from_slice(&(chunks.len() as u32 + 4).to_le_bytes());
        file.extend_from_slice(b"WEBP");
        file.extend(chunks);
        file.extend_from_slice(MARKER);
        file
    }

    fn holds(bytes: &[u8], part: &[u8]) -> bool {
        bytes.windows(part.len()).any(|window| window == part)
    }

    // The pixels, the orientation and the colour profile as a decoder reads them.
    fn read(bytes: &[u8], format: PhotoFormat) -> (Vec<u8>, Orientation, Option<Vec<u8>>) {
        let mut decoder = decoder(bytes, format).unwrap();
        let orientation = decoder.orientation().unwrap();
        let profile = decoder.icc_profile().unwrap();
        let image_format = match format {
            PhotoFormat::Jpeg => ImageFormat::Jpeg,
            PhotoFormat::Png => ImageFormat::Png,
            PhotoFormat::Webp => ImageFormat::WebP,
        };
        let pixels = image::load(Cursor::new(bytes), image_format)
            .unwrap()
            .into_bytes();
        (pixels, orientation, profile)
    }

    type File = fn(u8) -> Vec<u8>;

    const FILES: [(PhotoFormat, File); 3] = [
        (PhotoFormat::Jpeg, jpeg_file),
        (PhotoFormat::Png, png_file),
        (PhotoFormat::Webp, webp_file),
    ];

    #[test]
    fn the_metadata_goes_and_the_picture_the_profile_and_the_orientation_stay() {
        for (format, file) in FILES {
            for orientation in [1, 6] {
                let original = file(orientation);
                let stripped = strip_metadata(&original, format).unwrap();
                assert!(holds(&original, MARKER), "{format:?}");
                assert!(!holds(&stripped, MARKER), "{format:?}");
                assert_eq!(read(&stripped, format), read(&original, format));
                let (_, kept, profile) = read(&stripped, format);
                assert_eq!(kept.to_exif(), orientation, "{format:?}");
                assert_eq!(profile.as_deref(), Some(PROFILE), "{format:?}");
                assert_eq!(strip_metadata(&stripped, format).unwrap(), stripped);
            }
        }
    }

    #[test]
    fn the_png_checksum_is_the_one_of_the_format() {
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
    }

    #[test]
    fn a_jpeg_keeps_every_scan_and_one_with_no_end_is_copied_to_its_end() {
        // Two scans with a table between them, stuffed bytes, a restart marker and fill.
        let file = [
            b"\xff\xd8".to_vec(),
            segment(0xda, b"first"),
            b"\x01\xff\x00\xff\xd0\x02\xff".to_vec(),
            segment(0xc4, b"table"),
            segment(0xda, b"second"),
            b"\x03\xff\xff\xd9".to_vec(),
        ]
        .concat();
        assert_eq!(jpeg(&file, None).unwrap(), file);
        let cut = &file[..file.len() - 3];
        assert_eq!(jpeg(cut, None).unwrap(), cut);
    }

    #[test]
    fn a_jpeg_segment_with_an_impossible_length_is_refused() {
        assert!(matches!(
            jpeg(b"\xff\xd8\xff\xe1\x00\x01rest", None),
            Err(StripError::Layout)
        ));
    }

    proptest! {
        #[test]
        fn random_input_never_panics(body in vec(any::<u8>(), 0..512), oriented in any::<bool>()) {
            let tiff = orientation_tiff(Orientation::Rotate90);
            let exif = oriented.then_some(tiff.as_slice());
            let riff = [b"RIFF\xff\xff\0\0WEBP".as_slice(), &body].concat();
            let _layout = [
                jpeg(&[b"\xff\xd8".as_slice(), &body].concat(), exif),
                png(&[PNG_SIGNATURE, &body].concat(), exif),
                webp(&riff, exif),
                jpeg(&body, exif),
            ];
        }

        #[test]
        fn a_file_cut_off_or_damaged_never_panics(
            at in any::<prop::sample::Index>(),
            byte in any::<u8>(),
            orientation in 1u8..=8,
        ) {
            for (format, file) in FILES {
                let mut bytes = file(orientation);
                let index = at.index(bytes.len());
                let _cut = strip_metadata(&bytes[..index], format);
                bytes[index] = byte;
                let _damaged = strip_metadata(&bytes, format);
            }
        }
    }
}
