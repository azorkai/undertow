//! Cover art: fetched on the background pool, decoded and shrunk off the UI thread, kept as small
//! textures in an LRU so a big library does not grow memory without bound.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{ColorImage, Context, TextureHandle, TextureOptions};

/// Most textures kept at once.
const CAPACITY: usize = 160;

struct Loaded {
    key: String,
    image: Option<ColorImage>,
}

pub struct Images {
    textures: HashMap<String, TextureHandle>,
    order: VecDeque<String>,
    pending: HashSet<String>,
    failed: HashSet<String>,
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
}

impl Default for Images {
    fn default() -> Self {
        Self::new()
    }
}

/// Decode `bytes` and scale it down so its longest side is at most `max_px`.
pub fn decode_cover(bytes: &[u8], max_px: u32) -> Option<ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = if img.width().max(img.height()) > max_px {
        img.resize(max_px, max_px, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

impl Images {
    pub fn new() -> Self {
        let (tx, rx) = channel();
        Self {
            textures: HashMap::new(),
            order: VecDeque::new(),
            pending: HashSet::new(),
            failed: HashSet::new(),
            tx,
            rx,
        }
    }

    /// Texture for `url`, starting the download the first time it is asked for.
    pub fn get(&mut self, ctx: &Context, url: &str, max_px: u32) -> Option<TextureHandle> {
        while let Ok(done) = self.rx.try_recv() {
            self.pending.remove(&done.key);
            match done.image {
                Some(img) => {
                    let tex = ctx.load_texture(&done.key, img, TextureOptions::LINEAR);
                    self.textures.insert(done.key.clone(), tex);
                    self.order.push_back(done.key);
                    while self.order.len() > CAPACITY {
                        if let Some(old) = self.order.pop_front() {
                            self.textures.remove(&old);
                        }
                    }
                }
                None => {
                    self.failed.insert(done.key);
                }
            }
        }
        if let Some(t) = self.textures.get(url) {
            return Some(t.clone());
        }
        if self.pending.contains(url) || self.failed.contains(url) {
            return None;
        }
        self.pending.insert(url.to_string());
        let (tx, key, ctx2) = (self.tx.clone(), url.to_string(), ctx.clone());
        crate::net::spawn(move || {
            let image = crate::net::get_bytes(&key)
                .ok()
                .and_then(|b| decode_cover(&b, max_px));
            let _ = tx.send(Loaded { key, image });
            ctx2.request_repaint();
        });
        None
    }

    /// Downloads still in flight.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    pub fn loaded(&self) -> usize {
        self.textures.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 30, 30, 255]));
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn big_covers_are_shrunk_and_small_ones_kept() {
        let big = decode_cover(&png(1200, 1200), 256).unwrap();
        assert_eq!(big.resolution(), [256, 256]);
        let small = decode_cover(&png(100, 50), 256).unwrap();
        assert_eq!(small.resolution(), [100, 50]);
    }

    #[test]
    fn garbage_is_not_an_image() {
        assert!(decode_cover(b"not an image", 256).is_none());
    }
}
