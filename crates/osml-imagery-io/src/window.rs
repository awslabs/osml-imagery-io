//! [`Window`]: a pixel rectangle for windowed reads.

/// A pixel rectangle at a given resolution level.
///
/// `x` / `y` are the column / row of the top-left pixel; `width` / `height`
/// are in pixels. A window may extend past the image; a windowed read fills
/// the outside with the fill value. A zero `width` or `height` is rejected by
/// the read, not by construction.
///
/// ```
/// use osml_imagery_io::Window;
///
/// let w = Window::new(100, 50, 512, 256); // x (column), y (row), width, height
/// assert_eq!(w, Window::from((100, 50, 512, 256)));
/// assert!(!w.is_empty());
/// assert!(Window::new(0, 0, 0, 10).is_empty());
/// ```
///
/// [`read_window`](crate::ImageAssetProvider::read_window) has a full example.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Window {
    /// Column of the top-left pixel.
    pub x: u32,
    /// Row of the top-left pixel.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Window {
    /// A window from its top-left corner and size.
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Whether the window covers no pixels.
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

impl From<(u32, u32, u32, u32)> for Window {
    /// `(x, y, width, height)`, the order Python's `imread(window=…)` uses.
    fn from((x, y, width, height): (u32, u32, u32, u32)) -> Self {
        Self::new(x, y, width, height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_and_tuple_agree() {
        let w = Window::new(1, 2, 3, 4);
        assert_eq!(
            w,
            Window {
                x: 1,
                y: 2,
                width: 3,
                height: 4
            }
        );
        assert_eq!(Window::from((1, 2, 3, 4)), w);
    }

    #[test]
    fn empty_when_either_dimension_is_zero() {
        assert!(Window::new(0, 0, 0, 5).is_empty());
        assert!(Window::new(0, 0, 5, 0).is_empty());
        assert!(Window::default().is_empty());
        assert!(!Window::new(9, 9, 1, 1).is_empty());
    }
}
