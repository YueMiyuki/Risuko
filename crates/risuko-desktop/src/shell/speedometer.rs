use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::AnyThread as _;
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing as _, NSBezierPath, NSFont, NSFontAttributeName,
    NSFontWeightRegular, NSImage,
};
use objc2_foundation::{
    NSAttributedString, NSData, NSDictionary, NSPoint, NSRect, NSSize, NSString,
};

const HEIGHT: f64 = 18.;
const LOGO_PNG: &[u8] = include_bytes!("../../../icons/menu-bar.png");
const LOGO: NSRect = NSRect::new(NSPoint::new(0., 1.75), NSSize::new(18., 14.5));
const DOT: NSRect = NSRect::new(NSPoint::new(14.75, 12.75), NSSize::new(3., 3.));
const TEXT_START: f64 = 22.;
const TEXT_SIZE: f64 = 9.;
const BASELINES: [f64; 2] = [10.5, 2.];
const END_PAD: f64 = 2.;

pub struct Speedometer {
    logo: Retained<NSImage>,
    font: Retained<NSFont>,
    text_width: f64,
}

impl Speedometer {
    pub fn new() -> Option<Self> {
        // SAFETY: a constant of AppKit
        let weight = unsafe { NSFontWeightRegular };
        Some(Self {
            logo: NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(LOGO_PNG))?,
            font: NSFont::monospacedDigitSystemFontOfSize_weight(TEXT_SIZE, weight),
            text_width: 0.,
        })
    }

    fn line(&self, text: &str) -> Retained<NSAttributedString> {
        let font: &AnyObject = &self.font;
        // SAFETY: the name is a constant of AppKit and its value is a font, as it demands
        unsafe {
            let look = NSDictionary::from_slices(&[NSFontAttributeName], &[font]);
            NSAttributedString::new_with_attributes(&NSString::from_str(text), &look)
        }
    }

    // Upload stands above download. While something runs the item only grows, or its neighbours would jump
    pub fn draw(
        &mut self,
        speeds: Option<(&str, &str)>,
        is_active: bool,
        is_moving: bool,
    ) -> Retained<NSImage> {
        let lines = speeds.map(|(down, up)| [self.line(up), self.line(down)]);
        let mut width = LOGO.size.width + 1.;
        if let Some([up, down]) = &lines {
            let held = if is_moving { self.text_width } else { 0. };
            let widest = up.size().width.max(down.size().width).ceil();
            self.text_width = widest.max(held);
            width = TEXT_START + self.text_width + END_PAD;
        }
        let (logo, descent) = (self.logo.clone(), self.font.descender());
        let paint = RcBlock::new(move |_: NSRect| {
            logo.drawInRect(LOGO);
            if is_active {
                NSBezierPath::bezierPathWithOvalInRect(DOT).fill();
            }
            for (line, baseline) in lines.iter().flatten().zip(BASELINES) {
                line.drawAtPoint(NSPoint::new(TEXT_START, baseline + descent));
            }
            Bool::YES
        });
        let size = NSSize::new(width, HEIGHT);
        let image = NSImage::imageWithSize_flipped_drawingHandler(size, false, &paint);
        // The menu bar paints a template in its own colour
        image.setTemplate(true);
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_item_only_grows_while_something_is_moving() {
        let mut meter = Speedometer::new().expect("meter");
        let mut width = |speeds, is_moving| meter.draw(speeds, true, is_moving).size().width;
        let still = width(None, true);
        let narrow = width(Some(("0 B", "0 B")), true);
        let wide = width(Some(("312.5 KB", "0 B")), true);
        assert!(still < narrow && narrow < wide);
        assert_eq!(width(Some(("4 KB", "0 B")), true), wide);
        assert_eq!(width(Some(("0 B", "0 B")), false), narrow);
    }
}
