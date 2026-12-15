//! Normalize orientation on a newly copied JPEG before FilmCraft probes it.
use crate::workspace::Result;
use image::{
    DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, metadata::Orientation,
};
use std::{
    fs,
    io::BufReader,
    path::{Path, PathBuf},
};

pub(crate) struct PreparedPhoto {
    path: PathBuf,
    backup: Option<PathBuf>,
}
impl PreparedPhoto {
    pub(crate) fn commit(mut self) {
        if let Some(backup) = self.backup.take() {
            let _ = fs::remove_file(backup);
        }
    }
}
impl Drop for PreparedPhoto {
    fn drop(&mut self) {
        if let Some(backup) = &self.backup {
            let _ = fs::rename(backup, &self.path);
        }
    }
}

pub(crate) fn prepare(path: &Path) -> Result<Option<PreparedPhoto>> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(extension.as_str(), "jpg" | "jpeg" | "jpe" | "jfif") {
        return Ok(None);
    }
    if path.metadata().map_err(|e| e.to_string())?.len() > 64 << 20 {
        return Err("Photos larger than 64 MiB must be reduced before importing.".into());
    }
    let mut decoder = ImageReader::with_format(
        BufReader::new(fs::File::open(path).map_err(|e| e.to_string())?),
        ImageFormat::Jpeg,
    )
    .into_decoder()
    .map_err(|e| e.to_string())?;
    let orientation = decoder.orientation().map_err(|e| e.to_string())?;
    if orientation == Orientation::NoTransforms {
        return Ok(None);
    }
    if decoder.total_bytes() > 256 << 20 {
        return Err("This oriented photo is too large to prepare on this device.".into());
    }
    let profile = decoder.icc_profile().map_err(|e| e.to_string())?;
    let mut exif = decoder.exif_metadata().map_err(|e| e.to_string())?;
    if let Some(exif) = &mut exif {
        let _ = Orientation::remove_from_exif_chunk(exif);
    }
    let mut image = DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
    image.apply_orientation(orientation);
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100);
    if let Some(profile) = profile {
        encoder
            .set_icc_profile(profile)
            .map_err(|e| e.to_string())?;
    }
    if let Some(exif) = exif {
        encoder.set_exif_metadata(exif).map_err(|e| e.to_string())?;
    }
    encoder.encode_image(&image).map_err(|e| e.to_string())?;
    if bytes.len() > 64 << 20 {
        return Err("The prepared photo exceeds 64 MiB. Reduce it before importing.".into());
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let backup = path
        .parent()
        .ok_or("Photo directory is missing.")?
        .join(format!(".orientation-{stamp}.original"));
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&backup)
        .map_err(|e| e.to_string())?;
    if let Err(error) = fs::rename(path, &backup) {
        let _ = fs::remove_file(&backup);
        return Err(error.to_string());
    }
    let prepared = PreparedPhoto {
        path: path.to_path_buf(),
        backup: Some(backup),
    };
    filmcraft_format::atomic_write(path, &bytes).map_err(|e| e.to_string())?;
    Ok(Some(prepared))
}
