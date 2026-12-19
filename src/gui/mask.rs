//! A coverage mask: how much of each pixel a shape covers (0 = none, 255 =
//! all). Glyphs, box lines and blocks are all drawn as masks and blended over
//! the cell background at draw time.

/// Coverage values for a `w` x `h` rectangle whose top-left corner sits at
/// (`x`, `y`) relative to the top-left corner of the cell box. The position
/// may be negative while a glyph is being placed; masks that reach the cache
/// are always inside the box.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Mask {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    /// Row-major, `w * h` values.
    pub cov: Vec<u8>,
}

impl Mask {
    /// An all-zero mask.
    pub fn new(x: i32, y: i32, w: u32, h: u32) -> Self {
        Self {
            x,
            y,
            w,
            h,
            cov: vec![0; w as usize * h as usize],
        }
    }

    /// A mask with no pixels.
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// Memory this mask holds, for the cache budget.
    pub fn bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.cov.len()
    }

    /// Coverage at box coordinates (`x`, `y`); 0 outside the mask.
    pub fn at(&self, x: i32, y: i32) -> u8 {
        let (lx, ly) = (x - self.x, y - self.y);
        if lx < 0 || ly < 0 || lx >= self.w as i32 || ly >= self.h as i32 {
            return 0;
        }
        self.cov[ly as usize * self.w as usize + lx as usize]
    }

    /// Raise coverage to at least `v` over the box-coordinate rectangle
    /// `[x0, x1) x [y0, y1)`, clipped to the mask.
    pub fn fill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, v: u8) {
        let x0 = x0.max(self.x);
        let y0 = y0.max(self.y);
        let x1 = x1.min(self.x + self.w as i32);
        let y1 = y1.min(self.y + self.h as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for y in y0..y1 {
            let row = (y - self.y) as usize * self.w as usize;
            for c in &mut self.cov[row + (x0 - self.x) as usize..row + (x1 - self.x) as usize] {
                *c = (*c).max(v);
            }
        }
    }

    /// The part of the mask inside the box `[0, w) x [0, h)`, trimmed to the
    /// pixels that carry ink; an empty mask when nothing is left.
    pub fn cropped_to_box(&self, w: u32, h: u32) -> Mask {
        let x0 = self.x.max(0);
        let y0 = self.y.max(0);
        let x1 = (self.x + self.w as i32).min(w as i32);
        let y1 = (self.y + self.h as i32).min(h as i32);
        if x0 >= x1 || y0 >= y1 {
            return Mask::empty();
        }
        let mut out = Mask::new(x0, y0, (x1 - x0) as u32, (y1 - y0) as u32);
        for y in y0..y1 {
            for x in x0..x1 {
                out.cov[(y - y0) as usize * out.w as usize + (x - x0) as usize] = self.at(x, y);
            }
        }
        out.trimmed()
    }

    /// The smallest mask holding all non-zero pixels.
    pub fn trimmed(&self) -> Mask {
        let mut bounds: Option<(u32, u32, u32, u32)> = None;
        for y in 0..self.h {
            for x in 0..self.w {
                if self.cov[(y * self.w + x) as usize] != 0 {
                    bounds = Some(match bounds {
                        None => (x, y, x + 1, y + 1),
                        Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x + 1), d.max(y + 1)),
                    });
                }
            }
        }
        let Some((x0, y0, x1, y1)) = bounds else {
            return Mask::empty();
        };
        let mut out = Mask::new(self.x + x0 as i32, self.y + y0 as i32, x1 - x0, y1 - y0);
        for y in y0..y1 {
            for x in x0..x1 {
                out.cov[((y - y0) * out.w + (x - x0)) as usize] =
                    self.cov[(y * self.w + x) as usize];
            }
        }
        out
    }

    /// The same mask moved by (`dx`, `dy`).
    pub fn moved(mut self, dx: i32, dy: i32) -> Mask {
        self.x += dx;
        self.y += dy;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_clips_to_the_mask_and_keeps_the_larger_value() {
        let mut m = Mask::new(2, 3, 4, 2);
        m.fill(0, 0, 100, 100, 100);
        assert_eq!(m.at(2, 3), 100);
        assert_eq!(m.at(5, 4), 100);
        assert_eq!(m.at(6, 4), 0, "outside the mask");
        m.fill(3, 3, 4, 4, 50);
        assert_eq!(m.at(3, 3), 100, "a smaller value does not lower it");
        m.fill(3, 3, 4, 4, 200);
        assert_eq!(m.at(3, 3), 200);
        m.fill(9, 9, 12, 12, 255); // entirely outside: nothing happens
        assert_eq!(m.cov.iter().filter(|&&c| c == 255).count(), 0);
    }

    #[test]
    fn cropping_removes_what_sticks_out_of_the_box() {
        let mut m = Mask::new(-2, -1, 6, 4);
        m.fill(-2, -1, 4, 3, 255);
        let c = m.cropped_to_box(3, 2);
        assert_eq!((c.x, c.y, c.w, c.h), (0, 0, 3, 2));
        assert!(c.cov.iter().all(|&v| v == 255));
        // nothing inside the box
        let far = Mask::new(10, 10, 2, 2).cropped_to_box(3, 2);
        assert!(far.is_empty());
    }

    #[test]
    fn trimming_keeps_only_the_ink() {
        let mut m = Mask::new(0, 0, 6, 6);
        m.fill(2, 3, 4, 4, 9);
        let t = m.trimmed();
        assert_eq!((t.x, t.y, t.w, t.h), (2, 3, 2, 1));
        assert!(Mask::new(0, 0, 3, 3).trimmed().is_empty());
    }
}
