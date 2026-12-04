//! Complete PP-OCRv5 & PP-OCRv6 NCNN OCR pipeline with thread-confined worker pools.
//!
//! Reference models: `https://huggingface.co/qefro/pp-OCRv5-6-ncnn`
//! Reference pipeline: `https://github.com/qefro-ai/py-ocr-ncnn`
//! Native bindings: `https://github.com/Edwardssss/ncnn.rust` (`v0.4.1`, pinned SDK `20261020`)
//!
//! NCNN `Net` and `Extractor` handles are thread-affine (`!Send`, `!Sync`) and live strictly
//! inside dedicated OS worker threads receiving bounded jobs via cross-thread channels.

use crate::error::DbError;
use crate::inference_runtime::{
    BackendHealth, BackendHealthState, BackendKind, HardwareRequirements, InferenceBackend,
    InferenceInput, InferenceOutput, InferenceStream, ModelCapabilities, ModelLoadSpec,
    RuntimeFuture, RuntimeRequest, RuntimeResponse, StreamChunk, TokenAccounting,
};
use futures::stream;
use image::{DynamicImage, GenericImageView, ImageFormat, Rgb, RgbImage};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, RwLock};
use tracing::{info, warn};

/// Maximum decoded image byte count & pixel guard (prevents image decompression bombs).
pub const MAX_OCR_IMAGE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_OCR_PIXELS: u64 = 32_000_000;
pub const MAX_OCR_IMAGE_DIM: u32 = 8192;
pub const MAX_PDF_BYTES: usize = 32 * 1024 * 1024;

/// Detection / recognition parameters verified against `qefro/pp-OCRv5-6-ncnn/configs/`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrPipelineConfig {
    pub profile: String,
    pub padding: u32,
    pub max_side_len: u32,
    pub box_thres: f32,
    pub bitmap_thres: f32,
    pub unclip_ratio: f32,
    pub min_size: f32,
    pub max_candidates: usize,
    pub enable_angle_cls: bool,
    pub most_angle: bool,
    pub use_vulkan: bool,
    pub threads_per_worker: usize,
    pub pool_size: usize,
    pub max_pdf_pages: u32,
}

impl Default for OcrPipelineConfig {
    fn default() -> Self {
        Self {
            profile: "v5".to_string(),
            padding: 0,
            max_side_len: 768,
            box_thres: 0.45,
            bitmap_thres: 0.2,
            unclip_ratio: 1.4,
            min_size: 3.0,
            max_candidates: 1000,
            enable_angle_cls: true,
            most_angle: false,
            use_vulkan: false,
            threads_per_worker: 2,
            pool_size: 2,
            max_pdf_pages: 50,
        }
    }
}

/// Model stems and dictionary files resolved directly from `qefro/pp-OCRv5-6-ncnn/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrModelSpec {
    pub det_stem: &'static str,
    pub cls_stem: &'static str,
    pub rec_stem: &'static str,
    pub keys_file: &'static str,
    pub is_rtl_script: bool,
}

/// Resolve PP-OCRv5 / PP-OCRv6 stems & dictionary file for a language & profile.
pub fn resolve_ocr_model_spec(language: &str, profile: &str) -> Result<OcrModelSpec, DbError> {
    let lang = language.trim().to_ascii_lowercase();
    let prof = profile.trim().to_ascii_lowercase();

    match prof.as_str() {
        "v6_tiny" => {
            return Ok(OcrModelSpec {
                det_stem: "PP_OCRv6_tiny_det",
                cls_stem: "PP_LCNet_x0_25_textline_ori",
                rec_stem: "PP_OCRv6_tiny_rec",
                keys_file: "ppocr_keys_v6_tiny.txt",
                is_rtl_script: matches!(lang.as_str(), "ar" | "fa" | "ur"),
            });
        }
        "v6_small" => {
            return Ok(OcrModelSpec {
                det_stem: "PP_OCRv6_small_det",
                cls_stem: "PP_LCNet_x0_25_textline_ori",
                rec_stem: "PP_OCRv6_small_rec",
                keys_file: "ppocr_keys_v6.txt",
                is_rtl_script: matches!(lang.as_str(), "ar" | "fa" | "ur"),
            });
        }
        "v6_medium" | "v6" => {
            return Ok(OcrModelSpec {
                det_stem: "PP_OCRv6_medium_det",
                cls_stem: "PP_LCNet_x0_25_textline_ori",
                rec_stem: "PP_OCRv6_medium_rec",
                keys_file: "ppocr_keys_v6.txt",
                is_rtl_script: matches!(lang.as_str(), "ar" | "fa" | "ur"),
            });
        }
        "v5" | "mobile" | "" => {}
        other => {
            return Err(DbError::InvalidData(format!(
                "Unknown OCR profile '{}'; supported: v5, v6_tiny, v6_small, v6_medium",
                other
            )));
        }
    }

    let (rec_stem, keys_file, is_rtl_script) = match lang.as_str() {
        "en" | "" => ("en_PP-OCRv5_mobile_rec", "ppocr_keys_en.txt", false),
        "ta" | "tamil" => ("ta_PP-OCRv5_mobile_rec", "ppocr_keys_ta.txt", false),
        "te" | "telugu" => ("te_PP-OCRv5_mobile_rec", "ppocr_keys_te.txt", false),
        "hi" | "mr" | "ne" | "devanagari" => {
            ("devanagari_PP-OCRv5_mobile_rec", "ppocr_keys_devanagari.txt", false)
        }
        "ar" | "fa" | "ur" | "arabic" => ("arabic_PP-OCRv5_mobile_rec", "ppocr_keys_arabic.txt", true),
        "latin" | "de" | "fr" | "es" | "pt" | "it" => {
            ("latin_PP-OCRv5_mobile_rec", "ppocr_keys_latin.txt", false)
        }
        "ko" | "korean" => ("korean_PP-OCRv5_mobile_rec", "ppocr_keys_korean.txt", false),
        "th" | "thai" => ("th_PP-OCRv5_mobile_rec", "ppocr_keys_th.txt", false),
        "el" | "greek" => ("el_PP-OCRv5_mobile_rec", "ppocr_keys_el.txt", false),
        "ru" | "uk" | "eslav" => ("eslav_PP-OCRv5_mobile_rec", "ppocr_keys_eslav.txt", false),
        "bg" | "cyrillic" => ("cyrillic_PP-OCRv5_mobile_rec", "ppocr_keys_cyrillic.txt", false),
        "ch" | "zh" | "ja" => ("PP_OCRv5_mobile_rec", "ppocr_keys_v5.txt", false),
        _ => {
            return Err(DbError::InvalidData(format!(
                "Unsupported PP-OCRv5 language '{}'",
                language
            )));
        }
    };

    Ok(OcrModelSpec {
        det_stem: "PP_OCRv5_mobile_det",
        cls_stem: "PP_LCNet_x0_25_textline_ori",
        rec_stem,
        keys_file,
        is_rtl_script,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point2f {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrTextLine {
    pub text: String,
    pub confidence: f32,
    pub box_points: [Point2f; 4],
    pub box_score: f32,
    pub rotated_180: bool,
    pub angle_score: f32,
    pub page: u32,
}

/// Decode and validate input image bytes safely within memory/pixel limits.
pub fn decode_and_validate_image(bytes: &[u8]) -> Result<RgbImage, DbError> {
    if bytes.is_empty() || bytes.len() > MAX_OCR_IMAGE_BYTES {
        return Err(DbError::InvalidData(format!(
            "Image payload size {} outside bounds (1..={})",
            bytes.len(),
            MAX_OCR_IMAGE_BYTES
        )));
    }
    let format = image::guess_format(bytes).map_err(|e| {
        DbError::InvalidData(format!("Unsupported or unrecognized image format: {}", e))
    })?;
    match format {
        ImageFormat::Png
        | ImageFormat::Jpeg
        | ImageFormat::WebP
        | ImageFormat::Bmp
        | ImageFormat::Tiff
        | ImageFormat::Gif => {}
        other => {
            return Err(DbError::InvalidData(format!(
                "Image format {:?} not permitted by OCR policy",
                other
            )));
        }
    }

    let dyn_img = crate::security::decode_image_bounded(
        bytes,
        MAX_OCR_IMAGE_BYTES,
        MAX_OCR_PIXELS,
        MAX_OCR_IMAGE_DIM,
    )?;
    Ok(dyn_img.to_rgb8())
}

/// Compute stride-32 aligned resize targets preserving aspect ratio (matching DBNet).
pub fn compute_db_resize_dims(
    src_w: u32,
    src_h: u32,
    max_side_len: u32,
    stride: u32,
) -> (u32, u32, f32, f32) {
    let max_dim = src_w.max(src_h).max(1);
    let target = max_side_len.min(max_dim);
    let ratio = target as f32 / max_dim as f32;
    let s = stride.max(1);
    let rsz_h = (((src_h as f32 * ratio) as u32) / s * s).max(s);
    let rsz_w = (((src_w as f32 * ratio) as u32) / s * s).max(s);
    let ratio_h = rsz_h as f32 / src_h as f32;
    let ratio_w = rsz_w as f32 / src_w as f32;
    (rsz_w, rsz_h, ratio_w, ratio_h)
}

/// Normalize planar BGR NCNN tensor bytes matching DBNet (`ImageNet` mean/std).
pub fn normalize_dbnet_bgr_chw(rgb: &RgbImage, dst_w: u32, dst_h: u32) -> Vec<f32> {
    let resized = DynamicImage::ImageRgb8(rgb.clone())
        .resize_exact(dst_w, dst_h, image::imageops::FilterType::Triangle)
        .to_rgb8();
    let plane = (dst_w as usize) * (dst_h as usize);
    let mut out = vec![0.0f32; 3 * plane];
    let mean_bgr = [103.53f32, 116.28f32, 123.675f32];
    let norm_bgr = [1.0f32 / 57.375f32, 1.0f32 / 57.12f32, 1.0f32 / 58.395f32];

    for y in 0..dst_h {
        for x in 0..dst_w {
            let p = resized.get_pixel(x, y).0;
            let idx = (y as usize) * (dst_w as usize) + (x as usize);
            // RGB -> BGR planes matching `ncnn::Mat::PIXEL_BGR`
            out[idx] = (p[2] as f32 - mean_bgr[0]) * norm_bgr[0];
            out[plane + idx] = (p[1] as f32 - mean_bgr[1]) * norm_bgr[1];
            out[2 * plane + idx] = (p[0] as f32 - mean_bgr[2]) * norm_bgr[2];
        }
    }
    out
}

/// Normalize planar BGR CHW image using `(pixel - 127.5) / 127.5` (used by AngleNet & CRNNNet).
pub fn normalize_midpoint_bgr_chw(rgb: &RgbImage, dst_w: u32, dst_h: u32) -> Vec<f32> {
    let resized = if rgb.width() == dst_w && rgb.height() == dst_h {
        rgb.clone()
    } else {
        DynamicImage::ImageRgb8(rgb.clone())
            .resize_exact(dst_w, dst_h, image::imageops::FilterType::Triangle)
            .to_rgb8()
    };
    let plane = (dst_w as usize) * (dst_h as usize);
    let mut out = vec![0.0f32; 3 * plane];
    let inv = 1.0f32 / 127.5f32;
    for y in 0..dst_h {
        for x in 0..dst_w {
            let p = resized.get_pixel(x, y).0;
            let idx = (y as usize) * (dst_w as usize) + (x as usize);
            out[idx] = (p[2] as f32 - 127.5) * inv;
            out[plane + idx] = (p[1] as f32 - 127.5) * inv;
            out[2 * plane + idx] = (p[0] as f32 - 127.5) * inv;
        }
    }
    out
}

/// Smart resize to `160x80` for PP-LCNet textline orientation classifier with `(114, 114, 114)` padding.
pub fn angle_smart_resize(crop: &RgbImage) -> RgbImage {
    let target_w = 160u32;
    let target_h = 80u32;
    let max_downscale = 3.0f32;
    let ratio = target_h as f32 / crop.height().max(1) as f32;
    let rsz_w = ((crop.width() as f32) * ratio).max(1.0) as u32;

    if rsz_w < target_w {
        let resized = DynamicImage::ImageRgb8(crop.clone())
            .resize_exact(rsz_w, target_h, image::imageops::FilterType::Triangle)
            .to_rgb8();
        let mut canvas = RgbImage::from_pixel(target_w, target_h, Rgb([114, 114, 114]));
        image::imageops::replace(&mut canvas, &resized, 0, 0);
        canvas
    } else if (rsz_w as f32) < (target_w as f32) * max_downscale {
        DynamicImage::ImageRgb8(crop.clone())
            .resize_exact(target_w, target_h, image::imageops::FilterType::Triangle)
            .to_rgb8()
    } else {
        let crop_w = ((max_downscale * target_w as f32 / ratio) as u32)
            .min(crop.width())
            .max(1);
        let sub = image::imageops::crop_imm(crop, 0, 0, crop_w, crop.height()).to_image();
        DynamicImage::ImageRgb8(sub)
            .resize_exact(target_w, target_h, image::imageops::FilterType::Triangle)
            .to_rgb8()
    }
}

/// Extract candidate DB bounding quads + scores from float probability map `[h * w]`.
pub fn extract_db_boxes(
    prob_map: &[f32],
    map_w: usize,
    map_h: usize,
    src_w: u32,
    src_h: u32,
    ratio_w: f32,
    ratio_h: f32,
    cfg: &OcrPipelineConfig,
) -> Vec<([Point2f; 4], f32)> {
    if map_w == 0 || map_h == 0 || prob_map.len() < map_w * map_h {
        return Vec::new();
    }

    let mut visited = vec![false; map_w * map_h];
    let mut boxes = Vec::new();
    let mut queue = VecDeque::new();

    for y in 0..map_h {
        for x in 0..map_w {
            let start = y * map_w + x;
            if visited[start] || prob_map[start] <= cfg.bitmap_thres {
                continue;
            }
            visited[start] = true;
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut sum_prob = 0.0f64;
            let mut count = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                let idx = cy * map_w + cx;
                sum_prob += prob_map[idx] as f64;
                count += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                let neighbors = [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ];
                for (nx, ny) in neighbors {
                    if nx < map_w && ny < map_h {
                        let nidx = ny * map_w + nx;
                        if !visited[nidx] && prob_map[nidx] > cfg.bitmap_thres {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            if bw.max(bh) < cfg.min_size || count < 3 {
                continue;
            }
            let box_score = (sum_prob / count as f64) as f32;
            if box_score < cfg.box_thres {
                continue;
            }

            let quad = [
                Point2f {
                    x: min_x as f32,
                    y: min_y as f32,
                },
                Point2f {
                    x: (max_x + 1) as f32,
                    y: min_y as f32,
                },
                Point2f {
                    x: (max_x + 1) as f32,
                    y: (max_y + 1) as f32,
                },
                Point2f {
                    x: min_x as f32,
                    y: (max_y + 1) as f32,
                },
            ];

            let unclipped = unclip_quad(&quad, cfg.unclip_ratio);
            let mapped = [
                Point2f {
                    x: (unclipped[0].x / ratio_w - cfg.padding as f32).clamp(0.0, src_w as f32 - 1.0),
                    y: (unclipped[0].y / ratio_h - cfg.padding as f32).clamp(0.0, src_h as f32 - 1.0),
                },
                Point2f {
                    x: (unclipped[1].x / ratio_w - cfg.padding as f32).clamp(0.0, src_w as f32 - 1.0),
                    y: (unclipped[1].y / ratio_h - cfg.padding as f32).clamp(0.0, src_h as f32 - 1.0),
                },
                Point2f {
                    x: (unclipped[2].x / ratio_w - cfg.padding as f32).clamp(0.0, src_w as f32 - 1.0),
                    y: (unclipped[2].y / ratio_h - cfg.padding as f32).clamp(0.0, src_h as f32 - 1.0),
                },
                Point2f {
                    x: (unclipped[3].x / ratio_w - cfg.padding as f32).clamp(0.0, src_w as f32 - 1.0),
                    y: (unclipped[3].y / ratio_h - cfg.padding as f32).clamp(0.0, src_h as f32 - 1.0),
                },
            ];
            boxes.push((mapped, box_score));
            if boxes.len() >= cfg.max_candidates {
                break;
            }
        }
        if boxes.len() >= cfg.max_candidates {
            break;
        }
    }

    boxes
}

/// Expand polygon radially outward by `area * unclip_ratio / perimeter` (Shoelace formula).
pub fn unclip_quad(quad: &[Point2f; 4], unclip_ratio: f32) -> [Point2f; 4] {
    let mut area = 0.0f32;
    let mut perimeter = 0.0f32;
    for i in 0..4 {
        let a = quad[i];
        let b = quad[(i + 1) % 4];
        area += a.x * b.y - a.y * b.x;
        perimeter += ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt();
    }
    area = (area * 0.5).abs();
    if perimeter < 1e-6 {
        return *quad;
    }
    let dist = area * unclip_ratio / perimeter;
    let cx = quad.iter().map(|p| p.x).sum::<f32>() * 0.25;
    let cy = quad.iter().map(|p| p.y).sum::<f32>() * 0.25;

    let mut out = *quad;
    for p in &mut out {
        let dx = p.x - cx;
        let dy = p.y - cy;
        let len = (dx * dx + dy * dy).sqrt().max(1e-6);
        p.x += (dx / len) * dist;
        p.y += (dy / len) * dist;
    }
    out
}

/// Solve 3x3 perspective transform mapping destination `[w x h]` pixels back to source quad.
/// Automatically rotates vertical text crops (`height >= 1.5 * width`) 90° CCW.
pub fn perspective_crop_quad(src: &RgbImage, quad: &[Point2f; 4]) -> RgbImage {
    let w_top = ((quad[1].x - quad[0].x).powi(2) + (quad[1].y - quad[0].y).powi(2)).sqrt();
    let h_left = ((quad[3].x - quad[0].x).powi(2) + (quad[3].y - quad[0].y).powi(2)).sqrt();
    let crop_w = w_top.round().max(1.0) as u32;
    let crop_h = h_left.round().max(1.0) as u32;

    let dst_pts = [
        Point2f { x: 0.0, y: 0.0 },
        Point2f { x: crop_w as f32, y: 0.0 },
        Point2f { x: crop_w as f32, y: crop_h as f32 },
        Point2f { x: 0.0, y: crop_h as f32 },
    ];
    let Some(h_inv) = solve_homography(&dst_pts, quad) else {
        // Fallback axis-aligned crop
        let min_x = quad.iter().map(|p| p.x).fold(f32::INFINITY, f32::min).max(0.0) as u32;
        let min_y = quad.iter().map(|p| p.y).fold(f32::INFINITY, f32::min).max(0.0) as u32;
        return image::imageops::crop_imm(
            src,
            min_x.min(src.width().saturating_sub(1)),
            min_y.min(src.height().saturating_sub(1)),
            crop_w.min(src.width().saturating_sub(min_x).max(1)),
            crop_h.min(src.height().saturating_sub(min_y).max(1)),
        )
        .to_image();
    };

    let mut out = RgbImage::new(crop_w, crop_h);
    let max_x = src.width().saturating_sub(1) as f32;
    let max_y = src.height().saturating_sub(1) as f32;

    for y in 0..crop_h {
        for x in 0..crop_w {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let denom = h_inv[6] * fx + h_inv[7] * fy + 1.0;
            let sx = ((h_inv[0] * fx + h_inv[1] * fy + h_inv[2]) / denom).clamp(0.0, max_x);
            let sy = ((h_inv[3] * fx + h_inv[4] * fy + h_inv[5]) / denom).clamp(0.0, max_y);
            let px = sample_bilinear(src, sx, sy);
            out.put_pixel(x, y, px);
        }
    }

    if (out.height() as f32) >= (out.width() as f32) * 1.5 {
        image::imageops::rotate270(&out)
    } else {
        out
    }
}

fn sample_bilinear(img: &RgbImage, x: f32, y: f32) -> Rgb<u8> {
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(img.width().saturating_sub(1));
    let y1 = (y0 + 1).min(img.height().saturating_sub(1));
    let dx = x - x0 as f32;
    let dy = y - y0 as f32;
    let p00 = img.get_pixel(x0, y0).0;
    let p10 = img.get_pixel(x1, y0).0;
    let p01 = img.get_pixel(x0, y1).0;
    let p11 = img.get_pixel(x1, y1).0;

    let mut rgb = [0u8; 3];
    for c in 0..3 {
        let top = (p00[c] as f32) * (1.0 - dx) + (p10[c] as f32) * dx;
        let bot = (p01[c] as f32) * (1.0 - dx) + (p11[c] as f32) * dx;
        rgb[c] = (top * (1.0 - dy) + bot * dy).round().clamp(0.0, 255.0) as u8;
    }
    Rgb(rgb)
}

fn solve_homography(src: &[Point2f; 4], dst: &[Point2f; 4]) -> Option<[f32; 8]> {
    let mut a = [[0.0f64; 9]; 8];
    for i in 0..4 {
        let (sx, sy) = (src[i].x as f64, src[i].y as f64);
        let (dx, dy) = (dst[i].x as f64, dst[i].y as f64);
        a[2 * i] = [sx, sy, 1.0, 0.0, 0.0, 0.0, -dx * sx, -dx * sy, dx];
        a[2 * i + 1] = [0.0, 0.0, 0.0, sx, sy, 1.0, -dy * sx, -dy * sy, dy];
    }

    for col in 0..8 {
        let mut pivot = col;
        for row in (col + 1)..8 {
            if a[row][col].abs() > a[pivot][col].abs() {
                pivot = row;
            }
        }
        if a[pivot][col].abs() < 1e-10 {
            return None;
        }
        a.swap(col, pivot);
        let div = a[col][col];
        for k in col..9 {
            a[col][k] /= div;
        }
        for row in 0..8 {
            if row != col {
                let factor = a[row][col];
                for k in col..9 {
                    a[row][k] -= factor * a[col][k];
                }
            }
        }
    }

    let mut h = [0.0f32; 8];
    for i in 0..8 {
        h[i] = a[i][8] as f32;
    }
    Some(h)
}

/// CTC greedy decode matching `CRNNNet::Score2TextLine` (`blank_idx = 0`, collapse repeats).
pub fn ctc_greedy_decode(scores: &[f32], seq_len: usize, num_classes: usize, keys: &[String]) -> (String, f32) {
    if seq_len == 0 || num_classes == 0 || scores.len() < seq_len * num_classes || keys.len() != num_classes {
        return (String::new(), 0.0);
    }

    let mut text = String::new();
    let mut conf_sum = 0.0f64;
    let mut conf_count = 0usize;
    let mut prev_i: Option<usize> = None;

    for t in 0..seq_len {
        let row = &scores[t * num_classes..(t + 1) * num_classes];
        let mut best_i = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for (idx, &v) in row.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_i = idx;
            }
        }
        if best_i != 0 && Some(best_i) != prev_i {
            text.push_str(&keys[best_i]);
            conf_sum += best_v as f64;
            conf_count += 1;
        }
        prev_i = Some(best_i);
    }

    let avg_conf = if conf_count > 0 {
        (conf_sum / conf_count as f64) as f32
    } else {
        0.0
    };
    (text.trim().to_string(), avg_conf)
}

/// Reorder OCR lines into natural top-to-bottom, left-to-right reading order.
pub fn sort_lines_reading_order(lines: &mut [OcrTextLine]) {
    lines.sort_by(|a, b| {
        let ay = (a.box_points[0].y + a.box_points[3].y) * 0.5;
        let by = (b.box_points[0].y + b.box_points[3].y) * 0.5;
        let ah = (a.box_points[3].y - a.box_points[0].y).abs().max(8.0);
        let bh = (b.box_points[3].y - b.box_points[0].y).abs().max(8.0);
        let threshold = (ah.min(bh)) * 0.5;

        if a.page != b.page {
            a.page.cmp(&b.page)
        } else if (ay - by).abs() <= threshold {
            a.box_points[0]
                .x
                .partial_cmp(&b.box_points[0].x)
                .unwrap_or(std::cmp::Ordering::Equal)
        } else {
            ay.partial_cmp(&by).unwrap_or(std::cmp::Ordering::Equal)
        }
    });
}

/// Fix visual-order Arabic word/glyph reversal produced by LTR OCR boxes (ported from `py-ocr-ncnn`).
pub fn fix_arabic_visual_order(text: &str) -> String {
    let ar_count = text.chars().filter(|&c| is_arabic_char(c)).count();
    if ar_count < 2 {
        return text.to_string();
    }
    text.lines()
        .map(|line| {
            if line.chars().filter(|&c| is_arabic_char(c)).count() < 2 {
                return line.to_string();
            }
            let tokens: Vec<&str> = line.split_whitespace().collect();
            let logical_al = tokens
                .iter()
                .filter(|t| t.starts_with("ال") || t.starts_with("وال"))
                .count();
            let visual_al = tokens
                .iter()
                .filter(|t| t.ends_with("لا") || t.ends_with("لاو"))
                .count();
            if logical_al > visual_al || (visual_al == logical_al && ar_count < 12) {
                return line.to_string();
            }
            tokens
                .into_iter()
                .rev()
                .map(|t| {
                    if t.chars().all(is_arabic_char) {
                        t.chars().rev().collect::<String>()
                    } else {
                        t.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_arabic_char(c: char) -> bool {
    ('\u{0600}'..='\u{06FF}').contains(&c)
        || ('\u{0750}'..='\u{077F}').contains(&c)
        || ('\u{FB50}'..='\u{FDFF}').contains(&c)
        || ('\u{FE70}'..='\u{FEFF}').contains(&c)
}

/// Render PDF bytes to PNG page images in an isolated temporary directory using `pdftoppm`
/// with strict size, dimension, environment, timeout, and Linux RLIMIT caps.
pub async fn render_pdf_pages_sandboxed(
    pdf_bytes: &[u8],
    max_pages: u32,
) -> Result<Vec<RgbImage>, DbError> {
    if pdf_bytes.len() > MAX_PDF_BYTES {
        return Err(DbError::InvalidData(format!(
            "PDF payload {} bytes exceeds limit {}",
            pdf_bytes.len(),
            MAX_PDF_BYTES
        )));
    }
    if !pdf_bytes.starts_with(b"%PDF-") {
        return Err(DbError::InvalidData("Invalid PDF header".into()));
    }
    let tmp = tempfile::tempdir()?;
    let pdf_path = tmp.path().join("input.pdf");
    tokio::fs::write(&pdf_path, pdf_bytes).await?;
    let out_prefix = tmp.path().join("page");

    let mut cmd = tokio::process::Command::new("pdftoppm");
    cmd.args([
        "-png",
        "-r",
        "150",
        "-scale-to",
        "2048",
        "-f",
        "1",
        "-l",
        &max_pages.clamp(1, 100).to_string(),
    ])
    .arg(&pdf_path)
    .arg(&out_prefix)
    .env_clear()
    .env("PATH", std::env::var("PATH").unwrap_or_default())
    .current_dir(tmp.path())
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .kill_on_drop(true);

    #[cfg(target_os = "linux")]
    unsafe {
        cmd.pre_exec(|| {
            let mem_lim = libc::rlimit {
                rlim_cur: 1024 * 1024 * 1024,
                rlim_max: 1024 * 1024 * 1024,
            };
            libc::setrlimit(libc::RLIMIT_AS, &mem_lim);
            let cpu_lim = libc::rlimit {
                rlim_cur: 25,
                rlim_max: 30,
            };
            libc::setrlimit(libc::RLIMIT_CPU, &cpu_lim);
            let fsize_lim = libc::rlimit {
                rlim_cur: 64 * 1024 * 1024,
                rlim_max: 64 * 1024 * 1024,
            };
            libc::setrlimit(libc::RLIMIT_FSIZE, &fsize_lim);
            Ok(())
        });
    }

    let status = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.status())
    .await
    .map_err(|_| DbError::TimeoutError("Sandboxed PDF rendering timed out".into()))?
    .map_err(|e| {
        DbError::ConfigError(format!(
            "PDF rendering requires `pdftoppm` (poppler-utils) on PATH: {}",
            e
        ))
    })?;

    if !status.success() {
        return Err(DbError::InternalError(
            "pdftoppm returned non-zero status rendering PDF".into(),
        ));
    }

    let mut page_paths = Vec::new();
    for entry in std::fs::read_dir(tmp.path())? {
        let p = entry?.path();
        if p.extension().and_then(|s| s.to_str()) == Some("png") {
            page_paths.push(p);
        }
    }
    page_paths.sort();

    let mut pages = Vec::with_capacity(page_paths.len());
    for p in page_paths.into_iter().take(max_pages as usize) {
        let bytes = std::fs::read(&p)?;
        pages.push(decode_and_validate_image(&bytes)?);
    }
    Ok(pages)
}

#[allow(dead_code)]
struct OcrWorkerJob {
    pages: Vec<RgbImage>,
    language: String,
    profile: String,
    cfg: OcrPipelineConfig,
    model_dir: PathBuf,
    reply: oneshot::Sender<Result<Vec<OcrTextLine>, DbError>>,
}

/// Thread-confined worker pool keeping `ncnn_rust::Net` / `Extractor` handles strictly on owning threads.
pub struct NcnnOcrEngine {
    capabilities: ModelCapabilities,
    hardware: HardwareRequirements,
    cfg: OcrPipelineConfig,
    model_dir: RwLock<Option<PathBuf>>,
    worker_tx: RwLock<Option<mpsc::Sender<OcrWorkerJob>>>,
    active_requests: AtomicU32,
    total_completed: AtomicU64,
    total_failed: AtomicU64,
    last_error: RwLock<Option<String>>,
    warmed: AtomicBool,
}

impl NcnnOcrEngine {
    pub fn new(
        capabilities: ModelCapabilities,
        hardware: HardwareRequirements,
        cfg: OcrPipelineConfig,
    ) -> Self {
        Self {
            capabilities,
            hardware,
            cfg,
            model_dir: RwLock::new(None),
            worker_tx: RwLock::new(None),
            active_requests: AtomicU32::new(0),
            total_completed: AtomicU64::new(0),
            total_failed: AtomicU64::new(0),
            last_error: RwLock::new(None),
            warmed: AtomicBool::new(false),
        }
    }

    fn spawn_worker_pool(
        pool_size: usize,
        model_dir: PathBuf,
    ) -> mpsc::Sender<OcrWorkerJob> {
        let (tx, mut rx) = mpsc::channel::<OcrWorkerJob>(64);
        let (worker_txs, mut worker_rxs): (Vec<_>, Vec<_>) = (0..pool_size.max(1))
            .map(|_| std::sync::mpsc::sync_channel::<OcrWorkerJob>(16))
            .unzip();

        // Spawn dedicated OS threads where each thread owns thread-affine NCNN Nets
        for (idx, wrx) in worker_rxs.drain(..).enumerate() {
            let dir = model_dir.clone();
            std::thread::Builder::new()
                .name(format!("ncnn-ocr-worker-{}", idx))
                .spawn(move || run_thread_confined_ocr_worker(dir, wrx))
                .expect("failed to spawn NCNN OCR worker thread");
        }

        // Round-robin dispatcher
        tokio::spawn(async move {
            let mut next = 0usize;
            while let Some(job) = rx.recv().await {
                let target = &worker_txs[next % worker_txs.len()];
                next = next.wrapping_add(1);
                let _ = target.send(job);
            }
        });

        tx
    }
}

fn run_thread_confined_ocr_worker(
    _default_dir: PathBuf,
    rx: std::sync::mpsc::Receiver<OcrWorkerJob>,
) {
    #[cfg(feature = "inference-ncnn")]
    {
        // Maintain per-(language, profile) Net cache strictly on this worker thread!
        struct ThreadNets {
            det: ncnn_rust::Net,
            cls: ncnn_rust::Net,
            rec: ncnn_rust::Net,
            keys: Vec<String>,
        }
        let mut cache: HashMap<String, ThreadNets> = HashMap::new();

        while let Ok(job) = rx.recv() {
            let spec = match resolve_ocr_model_spec(&job.language, &job.profile) {
                Ok(s) => s,
                Err(e) => {
                    let _ = job.reply.send(Err(e));
                    continue;
                }
            };
            let key = format!("{}:{}:{}", job.model_dir.display(), job.profile, job.language);
            if !cache.contains_key(&key) {
                let load_res = (|| -> Result<ThreadNets, DbError> {
                    let load_net = |stem: &str| -> Result<ncnn_rust::Net, DbError> {
                        let mut net = ncnn_rust::Net::new()
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let mut opts = ncnn_rust::Options::new();
                        opts.set_num_threads(job.cfg.threads_per_worker.max(1) as i32);
                        net.set_options(&opts)
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let param = job.model_dir.join(format!("{}.param", stem));
                        let bin = job.model_dir.join(format!("{}.bin", stem));
                        net.load(param.as_path(), bin.as_path())
                            .map_err(|e| DbError::InternalError(format!("ncnn load {} failed: {}", stem, e)))?;
                        Ok(net)
                    };
                    let keys_path = job.model_dir.join(spec.keys_file);
                    let raw_keys = std::fs::read_to_string(&keys_path)?;
                    let keys: Vec<String> = raw_keys.lines().map(|l| l.to_string()).collect();
                    Ok(ThreadNets {
                        det: load_net(spec.det_stem)?,
                        cls: load_net(spec.cls_stem)?,
                        rec: load_net(spec.rec_stem)?,
                        keys,
                    })
                })();
                match load_res {
                    Ok(nets) => {
                        cache.insert(key.clone(), nets);
                    }
                    Err(e) => {
                        let _ = job.reply.send(Err(e));
                        continue;
                    }
                }
            }

            let nets = cache.get_mut(&key).unwrap();
            let result = execute_ncnn_pages(nets, &job.pages, &job.cfg, spec.is_rtl_script);
            let _ = job.reply.send(result);
        }

        fn execute_ncnn_pages(
            nets: &mut ThreadNets,
            pages: &[RgbImage],
            cfg: &OcrPipelineConfig,
            is_rtl_script: bool,
        ) -> Result<Vec<OcrTextLine>, DbError> {
            let mut all_lines = Vec::new();
            for (page_idx, rgb) in pages.iter().enumerate() {
                let (rw, rh, ratio_w, ratio_h) =
                    compute_db_resize_dims(rgb.width(), rgb.height(), cfg.max_side_len, 32);
                let det_chw = normalize_dbnet_bgr_chw(rgb, rw, rh);
                let det_dims = [rw as usize, rh as usize, 3];
                let det_out = nets
                    .det
                    .infer(
                        &[("input", ncnn_rust::Input::borrowed(&det_chw, &det_dims))],
                        &["output"],
                        ncnn_rust::TensorWidth::Fp32,
                    )
                    .map_err(|e| DbError::InternalError(format!("DBNet infer failed: {}", e)))?;
                let det_mat = &det_out["output"];
                let info = det_mat.info();
                let prob_vals = det_mat
                    .to_f32()
                    .map_err(|e| DbError::InternalError(e.to_string()))?;

                let boxes = extract_db_boxes(
                    &prob_vals,
                    info.w.max(1) as usize,
                    info.h.max(1) as usize,
                    rgb.width(),
                    rgb.height(),
                    ratio_w,
                    ratio_h,
                    cfg,
                );

                for (quad, box_score) in boxes {
                    let mut crop = perspective_crop_quad(rgb, &quad);
                    let mut rotated_180 = false;
                    let mut angle_score = 1.0f32;
                    if cfg.enable_angle_cls {
                        let resized_cls = angle_smart_resize(&crop);
                        let cls_chw = normalize_midpoint_bgr_chw(&resized_cls, 160, 80);
                        if let Ok(cls_out) = nets.cls.infer(
                            &[("input", ncnn_rust::Input::borrowed(&cls_chw, &[160, 80, 3]))],
                            &["output"],
                            ncnn_rust::TensorWidth::Fp32,
                        ) {
                            if let Ok(scores) = cls_out["output"].to_f32() {
                                if scores.len() >= 2 && scores[1] > scores[0] {
                                    rotated_180 = true;
                                    angle_score = scores[1];
                                    crop = image::imageops::rotate180(&crop);
                                } else if let Some(&s0) = scores.first() {
                                    angle_score = s0;
                                }
                            }
                        }
                    }

                    let ratio = 48.0f32 / crop.height().max(1) as f32;
                    let rec_w = ((crop.width() as f32 * ratio) as u32).clamp(1, 960);
                    let rec_chw = normalize_midpoint_bgr_chw(&crop, rec_w, 48);
                    let rec_out = nets
                        .rec
                        .infer(
                            &[("input", ncnn_rust::Input::borrowed(&rec_chw, &[rec_w as usize, 48, 3]))],
                            &["output"],
                            ncnn_rust::TensorWidth::Fp32,
                        )
                        .map_err(|e| DbError::InternalError(format!("CRNN infer failed: {}", e)))?;
                    let rec_mat = &rec_out["output"];
                    let rinfo = rec_mat.info();
                    let rvals = rec_mat
                        .to_f32()
                        .map_err(|e| DbError::InternalError(e.to_string()))?;
                    let (mut text, conf) = ctc_greedy_decode(
                        &rvals,
                        rinfo.h.max(1) as usize,
                        rinfo.w.max(1) as usize,
                        &nets.keys,
                    );
                    if is_rtl_script {
                        text = fix_arabic_visual_order(&text);
                    }
                    all_lines.push(OcrTextLine {
                        text,
                        confidence: conf,
                        box_points: quad,
                        box_score,
                        rotated_180,
                        angle_score,
                        page: (page_idx + 1) as u32,
                    });
                }
            }
            sort_lines_reading_order(&mut all_lines);
            Ok(all_lines)
        }
    }

    #[cfg(not(feature = "inference-ncnn"))]
    {
        while let Ok(job) = rx.recv() {
            let _ = job.reply.send(Err(DbError::ConfigError(
                "PP-OCRv5/v6 NCNN execution requires building with `--features inference-ncnn` and NCNN_INSTALL_DIR".into(),
            )));
        }
    }
}

impl InferenceBackend for NcnnOcrEngine {
    fn backend_kind(&self) -> BackendKind {
        BackendKind::NcnnOcr
    }

    fn capabilities(&self) -> &ModelCapabilities {
        &self.capabilities
    }

    fn hardware_requirements(&self) -> &HardwareRequirements {
        &self.hardware
    }

    fn load_model<'a>(&'a self, spec: ModelLoadSpec) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            let dir = if spec.model_dir.exists() {
                spec.model_dir.clone()
            } else {
                spec.primary_file
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf()
            };
            let tx = Self::spawn_worker_pool(self.cfg.pool_size, dir.clone());
            *self.model_dir.write().await = Some(dir);
            *self.worker_tx.write().await = Some(tx);
            info!(model_id = %spec.model_id, "Initialized thread-confined NCNN OCR worker pool");
            Ok(())
        })
    }

    fn unload_model<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            *self.worker_tx.write().await = None;
            *self.model_dir.write().await = None;
            self.warmed.store(false, Ordering::SeqCst);
            Ok(())
        })
    }

    fn warmup<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            if self.worker_tx.read().await.is_none() {
                return Err(DbError::InvalidOperation("OCR worker pool not loaded".into()));
            }
            self.warmed.store(true, Ordering::SeqCst);
            Ok(())
        })
    }

    fn health_check<'a>(&'a self) -> RuntimeFuture<'a, BackendHealth> {
        Box::pin(async move {
            let loaded = self.worker_tx.read().await.is_some();
            BackendHealth {
                model_id: self.capabilities.model_id.clone(),
                backend: BackendKind::NcnnOcr,
                state: if loaded {
                    BackendHealthState::Healthy
                } else {
                    BackendHealthState::Unloaded
                },
                active_requests: self.active_requests.load(Ordering::Relaxed),
                queued_requests: 0,
                total_completed: self.total_completed.load(Ordering::Relaxed),
                total_failed: self.total_failed.load(Ordering::Relaxed),
                last_error: self.last_error.read().await.clone(),
            }
        })
    }

    fn execute<'a>(
        &'a self,
        request: RuntimeRequest,
    ) -> RuntimeFuture<'a, Result<RuntimeResponse, DbError>> {
        Box::pin(async move {
            self.active_requests.fetch_add(1, Ordering::Relaxed);
            let start = std::time::Instant::now();

            let res = async {
                let (data, mime_type, language, profile, is_pdf) = match request.input {
                    InferenceInput::Ocr {
                        data,
                        mime_type,
                        language,
                        profile,
                        is_pdf,
                    } => (data, mime_type, language, profile, is_pdf),
                    other => {
                        return Err(DbError::InvalidData(format!(
                            "Unsupported input for NcnnOcrEngine: {:?}",
                            other
                        )))
                    }
                };

                let _spec = resolve_ocr_model_spec(&language, &profile)?;
                let pages = if is_pdf || mime_type.eq_ignore_ascii_case("application/pdf") {
                    render_pdf_pages_sandboxed(&data, self.cfg.max_pdf_pages).await?
                } else {
                    vec![decode_and_validate_image(&data)?]
                };
                let page_count = pages.len() as u32;

                let model_dir = self
                    .model_dir
                    .read()
                    .await
                    .clone()
                    .ok_or_else(|| DbError::NotFound("OCR models not loaded".into()))?;
                let tx = self
                    .worker_tx
                    .read()
                    .await
                    .clone()
                    .ok_or_else(|| DbError::NotFound("OCR worker pool not active".into()))?;

                let (reply_tx, reply_rx) = oneshot::channel();
                tx.send(OcrWorkerJob {
                    pages,
                    language: language.clone(),
                    profile: profile.clone(),
                    cfg: self.cfg.clone(),
                    model_dir,
                    reply: reply_tx,
                })
                .await
                .map_err(|_| DbError::InternalError("OCR worker pool channel closed".into()))?;

                let lines = reply_rx
                    .await
                    .map_err(|_| DbError::InternalError("OCR worker crashed before replying".into()))??;

                let full_text = lines
                    .iter()
                    .filter(|l| !l.text.trim().is_empty())
                    .map(|l| l.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let avg_conf = if lines.is_empty() {
                    0.0
                } else {
                    lines.iter().map(|l| l.confidence).sum::<f32>() / lines.len() as f32
                };

                let lines_json = serde_json::json!({
                    "type": "ocr",
                    "engine": "ncnn-pp-ocr",
                    "profile": profile,
                    "language": language,
                    "pages": page_count,
                    "confidence": avg_conf,
                    "lines": lines,
                });

                Ok(RuntimeResponse {
                    request_id: request.request_id,
                    model_id: request.model_id,
                    output: InferenceOutput::Ocr {
                        full_text,
                        lines_json,
                        pages: page_count,
                        language,
                    },
                    accounting: TokenAccounting {
                        ocr_pages: page_count,
                        compute_latency_ms: start.elapsed().as_millis() as u64,
                        ..Default::default()
                    },
                })
            }
            .await;

            self.active_requests.fetch_sub(1, Ordering::Relaxed);
            match &res {
                Ok(_) => {
                    self.total_completed.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    self.total_failed.fetch_add(1, Ordering::Relaxed);
                    *self.last_error.write().await = Some(e.to_string());
                    warn!(error = %e, "OCR execution failed");
                }
            }
            res
        })
    }

    fn execute_stream<'a>(
        &'a self,
        request: RuntimeRequest,
    ) -> RuntimeFuture<'a, Result<InferenceStream, DbError>> {
        Box::pin(async move {
            let req_id = request.request_id.clone();
            let resp = self.execute(request).await?;
            let text = serde_json::to_string(&resp.output)?;
            let chunk = StreamChunk {
                request_id: req_id,
                index: 0,
                text_delta: Some(text),
                audio_pcm_bytes: None,
                finish_reason: Some("stop".into()),
                accounting: Some(resp.accounting),
            };
            Ok(Box::pin(stream::once(async move { Ok(chunk) })) as InferenceStream)
        })
    }

    fn cancel_request(&self, _request_id: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ocr_language_and_profile_resolution() {
        let ta = resolve_ocr_model_spec("ta", "v5").unwrap();
        assert_eq!(ta.rec_stem, "ta_PP-OCRv5_mobile_rec");
        assert_eq!(ta.keys_file, "ppocr_keys_ta.txt");

        let hi = resolve_ocr_model_spec("hi", "v5").unwrap();
        assert_eq!(hi.rec_stem, "devanagari_PP-OCRv5_mobile_rec");

        let ar = resolve_ocr_model_spec("ar", "v5").unwrap();
        assert!(ar.is_rtl_script);

        let v6 = resolve_ocr_model_spec("en", "v6_small").unwrap();
        assert_eq!(v6.det_stem, "PP_OCRv6_small_det");
        assert_eq!(v6.rec_stem, "PP_OCRv6_small_rec");
    }

    #[test]
    fn test_db_box_extraction_unclip_perspective_and_ctc_decode() {
        // Synthetic 64x64 prob map with bright horizontal text band
        let mut prob = vec![0.0f32; 64 * 64];
        for y in 20..30 {
            for x in 10..50 {
                prob[y * 64 + x] = 0.9;
            }
        }
        let cfg = OcrPipelineConfig::default();
        let boxes = extract_db_boxes(&prob, 64, 64, 256, 256, 0.25, 0.25, &cfg);
        assert_eq!(boxes.len(), 1);
        assert!(boxes[0].1 >= 0.89);

        // Perspective crop on synthetic image
        let img = RgbImage::from_pixel(256, 256, Rgb([240, 240, 240]));
        let crop = perspective_crop_quad(&img, &boxes[0].0);
        assert!(crop.width() > 0 && crop.height() > 0);

        // CTC decode collapsing repeats and blanks
        let keys = vec!["".into(), "h".into(), "i".into()];
        // 4 steps x 3 classes: "h", "h", blank, "i"
        let scores = vec![
            0.05, 0.90, 0.05,
            0.05, 0.85, 0.10,
            0.95, 0.03, 0.02,
            0.02, 0.03, 0.95,
        ];
        let (decoded, conf) = ctc_greedy_decode(&scores, 4, 3, &keys);
        assert_eq!(decoded, "hi");
        assert!((conf - 0.925).abs() < 1e-4);
    }

    #[test]
    fn test_arabic_visual_order_and_reading_order_sort() {
        let mut lines = vec![
            OcrTextLine {
                text: "second-on-top".into(),
                confidence: 0.9,
                box_points: [
                    Point2f { x: 100.0, y: 10.0 },
                    Point2f { x: 200.0, y: 10.0 },
                    Point2f { x: 200.0, y: 30.0 },
                    Point2f { x: 100.0, y: 30.0 },
                ],
                box_score: 0.9,
                rotated_180: false,
                angle_score: 1.0,
                page: 1,
            },
            OcrTextLine {
                text: "first-on-top".into(),
                confidence: 0.9,
                box_points: [
                    Point2f { x: 10.0, y: 12.0 },
                    Point2f { x: 90.0, y: 12.0 },
                    Point2f { x: 90.0, y: 32.0 },
                    Point2f { x: 10.0, y: 32.0 },
                ],
                box_score: 0.9,
                rotated_180: false,
                angle_score: 1.0,
                page: 1,
            },
        ];
        sort_lines_reading_order(&mut lines);
        assert_eq!(lines[0].text, "first-on-top");
        assert_eq!(lines[1].text, "second-on-top");

        let logical = "كل هذه الأفكار المغلوطة";
        assert_eq!(fix_arabic_visual_order(logical), logical);
        let visual = "ةطولغملا راكفألا هذه لك";
        assert_eq!(fix_arabic_visual_order(visual), logical);
    }
}
