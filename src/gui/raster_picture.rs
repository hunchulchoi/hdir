//! The real picture of a window, over the cells of its half blocks
//! (HDIR-183).

use std::sync::Arc;

use super::{Raster, blend, resolve};
use crate::picture::{Picture, scaled, shrink};
use crate::picture_layer::Shown;

/// A picture scaled for an area, kept until the picture or the area's size in
/// pixels changes.
pub(super) struct Fitted {
    picture: Arc<Picture>,
    area: (u32, u32),
    width: u32,
    height: u32,
    /// RGBA8, `width` × `height`.
    rgba: Vec<u8>,
}

impl Fitted {
    /// `picture` inside `area` pixels, never larger than itself.
    fn new(picture: &Arc<Picture>, area: (u32, u32)) -> Fitted {
        let (w, h) = (picture.width.max(1), picture.height.max(1));
        let (aw, ah) = area;
        let (mut width, mut height) = if w <= aw && h <= ah {
            (w, h)
        } else if u64::from(w) * u64::from(ah) >= u64::from(h) * u64::from(aw) {
            (aw, scaled(h, aw, w))
        } else {
            (scaled(w, ah, h), ah)
        };
        // what is kept of it is all there is to draw from
        let from = (picture.thumb_width, picture.thumb_height);
        if width > from.0 || height > from.1 {
            (width, height) = from;
        }
        let whole = from.0 as usize * from.1 as usize * 4;
        let rgba = if picture.rgba.len() < whole || whole == 0 {
            (width, height) = (0, 0);
            Vec::new()
        } else {
            shrink(from, (width, height), |x, y| {
                let i = (y as usize * from.0 as usize + x as usize) * 4;
                picture.rgba[i..i + 4].try_into().unwrap_or_default()
            })
        };
        Fitted {
            picture: Arc::clone(picture),
            area,
            width,
            height,
            rgba,
        }
    }
}

impl Raster {
    /// Make what lies over the cells be `wanted`.
    pub(super) fn lay_picture(&mut self, wanted: Option<&Shown>) {
        let same = match (&self.picture, wanted) {
            (Some(a), Some(b)) => {
                a.area == b.area
                    && Arc::ptr_eq(&a.picture, &b.picture)
                    && a.background == b.background
            }
            (None, None) => true,
            _ => false,
        };
        if same && !self.picture_stale {
            return;
        }
        if !same && let Some(old) = self.picture.take() {
            self.paint_area(&old);
        }
        if let Some(new) = wanted {
            self.blit_picture(new);
            self.picture = Some(new.clone());
        }
        self.picture_stale = false;
    }

    /// Draw the cells under `over` again.
    fn paint_area(&mut self, over: &Shown) {
        let area = over.area;
        for y in area.y..area.bottom().min(self.rows) {
            if area.x >= self.cols {
                break;
            }
            let (mut x, _) = self.glyph_at(area.x, y);
            while x < area.right().min(self.cols) {
                let (_, end) = self.glyph_at(x, y);
                self.paint(x, y, u32::from(end - x));
                x = end;
            }
        }
    }

    fn blit_picture(&mut self, shown: &Shown) {
        let area = shown.area;
        let cols = area.right().min(self.cols).saturating_sub(area.x);
        let rows = area.bottom().min(self.rows).saturating_sub(area.y);
        if cols == 0 || rows == 0 {
            return;
        }
        let size = (
            u32::from(area.width) * self.cell.w,
            u32::from(area.height) * self.cell.h,
        );
        let kept = self.fitted.take();
        let fitted = kept
            .filter(|f| f.area == size && Arc::ptr_eq(&f.picture, &shown.picture))
            .unwrap_or_else(|| {
                self.fits += 1;
                Fitted::new(&shown.picture, size)
            });
        let background = resolve(shown.background, false);
        let stride = self.px_w as usize;
        let (ox, oy) = (
            u32::from(area.x) * self.cell.w,
            u32::from(area.y) * self.cell.h,
        );
        let (width, height) = (u32::from(cols) * self.cell.w, u32::from(rows) * self.cell.h);
        for y in oy..oy + height {
            let start = y as usize * stride + ox as usize;
            self.pixels[start..start + width as usize].fill(background);
        }
        // centred
        let (left, top) = ((size.0 - fitted.width) / 2, (size.1 - fitted.height) / 2);
        for (i, p) in fitted.rgba.as_chunks::<4>().0.iter().enumerate() {
            let x = left + i as u32 % fitted.width;
            let y = top + i as u32 / fitted.width;
            if x >= width || y >= height {
                continue;
            }
            let at = (oy + y) as usize * stride + (ox + x) as usize;
            let colour = u32::from_be_bytes([0, p[0], p[1], p[2]]);
            self.pixels[at] = blend(colour, self.pixels[at], p[3]);
        }
        for y in area.y..area.y + rows {
            let span = &mut self.dirty[usize::from(y)];
            let (from, to) = (area.x, area.x + cols);
            *span = Some(span.map_or((from, to), |(a, b)| (a.min(from), b.max(to))));
        }
        self.fitted = Some(fitted);
    }
}
