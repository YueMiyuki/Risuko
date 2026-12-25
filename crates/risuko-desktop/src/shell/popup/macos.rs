use gpui_kit::{App, DisplayId};
use objc2::encode::{Encode, Encoding};
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};

use super::placement::{work_of, Area, Surroundings};
use crate::shell::tray;

#[repr(C)]
#[derive(Clone, Copy)]
struct MacPoint {
    x: f64,
    y: f64,
}
// SAFETY: matches 64-bit macOS CGPoint layout and Objective-C encoding
unsafe impl Encode for MacPoint {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MacSize {
    width: f64,
    height: f64,
}
// SAFETY: matches 64-bit macOS CGSize layout and Objective-C encoding
unsafe impl Encode for MacSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MacRect {
    origin: MacPoint,
    size: MacSize,
}
// SAFETY: matches 64-bit macOS CGRect layout and Objective-C encoding
unsafe impl Encode for MacRect {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[MacPoint::ENCODING, MacSize::ENCODING]);
}

// Asked from AppKit, which knows the screen of the status item
pub(super) fn surroundings(cx: &App) -> Surroundings {
    let primary = cx.primary_display();
    let primary_id = primary.as_ref().map(|d| d.id());
    let Some((number, work, icon)) = icon_and_screen(cx) else {
        return Surroundings {
            display: primary_id,
            work: work_of(primary.as_ref()),
            icon: None,
        };
    };
    let id = (number != 0).then(|| DisplayId::new(u64::from(number)));
    let known = id.filter(|id| cx.displays().iter().any(|d| d.id() == *id));
    Surroundings {
        display: known.or(primary_id),
        work,
        icon,
    }
}

fn icon_and_screen(cx: &App) -> Option<(u32, Area, Option<Area>)> {
    // SAFETY: called on the AppKit main thread inside GPUI callbacks
    unsafe {
        let mut icon_frame: Option<MacRect> = None;
        let mut screen: *mut AnyObject = std::ptr::null_mut();

        if let Some(status_item) = tray::icon(cx).and_then(|icon| icon.ns_status_item()) {
            let button: *mut AnyObject = msg_send![&*status_item, button];
            if !button.is_null() {
                let btn_window: *mut AnyObject = msg_send![button, window];
                if !btn_window.is_null() {
                    let frame: MacRect = msg_send![btn_window, frame];
                    let win_screen: *mut AnyObject = msg_send![btn_window, screen];
                    icon_frame = Some(frame);
                    screen = win_screen;
                }
            }
        }

        if screen.is_null() {
            screen = msg_send![class!(NSScreen), mainScreen];
        }
        if screen.is_null() {
            let screens: *mut AnyObject = msg_send![class!(NSScreen), screens];
            if !screens.is_null() {
                screen = msg_send![screens, firstObject];
            }
        }
        if screen.is_null() {
            return None;
        }

        let screen_frame: MacRect = msg_send![screen, frame];
        let visible_frame: MacRect = msg_send![screen, visibleFrame];

        let desc: *mut AnyObject = msg_send![screen, deviceDescription];
        let key: *mut AnyObject = msg_send![
            class!(NSString),
            stringWithUTF8String: c"NSScreenNumber".as_ptr()
        ];
        let num_obj: *mut AnyObject = if !desc.is_null() && !key.is_null() {
            msg_send![desc, objectForKey: key]
        } else {
            std::ptr::null_mut()
        };
        let display_id: u32 = if !num_obj.is_null() {
            msg_send![num_obj, unsignedIntValue]
        } else {
            0
        };

        let screen_top = screen_frame.origin.y + screen_frame.size.height;
        let wa_x = visible_frame.origin.x - screen_frame.origin.x;
        let wa_y = screen_top - (visible_frame.origin.y + visible_frame.size.height);
        let work = Area::new(
            wa_x,
            wa_y,
            visible_frame.size.width,
            visible_frame.size.height,
        );

        let icon = icon_frame.and_then(|f| {
            let on_screen = f.size.width > 0.0
                && f.size.height > 0.0
                && f.origin.x >= screen_frame.origin.x
                && (f.origin.x + f.size.width)
                    <= (screen_frame.origin.x + screen_frame.size.width + 1.0);
            if !on_screen {
                return None;
            }
            let ix = f.origin.x - screen_frame.origin.x;
            let iy = screen_top - (f.origin.y + f.size.height);
            Some(Area::new(ix, iy, f.size.width, f.size.height))
        });

        Some((display_id, work, icon))
    }
}
