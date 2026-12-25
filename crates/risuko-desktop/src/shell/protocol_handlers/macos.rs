use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{OSStatus, TCFType};
use core_foundation::string::{CFString, CFStringRef};

use crate::APP_IDENTIFIER;

pub const RESET_BY_INSTALLER: bool = false;

#[link(name = "CoreServices", kind = "framework")]
extern "C" {
    fn LSCopyDefaultHandlerForURLScheme(scheme: CFStringRef) -> CFStringRef;
    fn LSCopyAllHandlersForURLScheme(scheme: CFStringRef) -> CFArrayRef;
    fn LSSetDefaultHandlerForURLScheme(scheme: CFStringRef, handler: CFStringRef) -> OSStatus;
}

pub fn supported() -> bool {
    true
}

fn default_handler(scheme: &str) -> Option<String> {
    let scheme = CFString::new(scheme);
    // SAFETY: scheme is a valid CFString; returned non-null CFString is owned per Copy rule
    let handler = unsafe { LSCopyDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef()) };
    if handler.is_null() {
        return None;
    }
    // SAFETY: handler is a non-null owned CFString
    Some(unsafe { CFString::wrap_under_create_rule(handler) }.to_string())
}

fn all_handlers(scheme: &str) -> Vec<String> {
    let scheme = CFString::new(scheme);
    // SAFETY: scheme is a valid CFString; returned non-null CFArray is owned per Copy rule
    let handlers = unsafe { LSCopyAllHandlersForURLScheme(scheme.as_concrete_TypeRef()) };
    if handlers.is_null() {
        return Vec::new();
    }
    // SAFETY: handlers is a non-null owned CFArray of CFString
    let handlers: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(handlers) };
    handlers.iter().map(|h| h.to_string()).collect()
}

pub fn default_check() -> fn(&str) -> bool {
    is_default
}

pub fn is_default(scheme: &str) -> bool {
    default_handler(scheme).is_some_and(|h| h.eq_ignore_ascii_case(APP_IDENTIFIER))
}

pub fn set_default(scheme: &str, enabled: bool) -> Result<(), String> {
    let target = if enabled {
        APP_IDENTIFIER.to_string()
    } else {
        if !is_default(scheme) {
            return Ok(());
        }
        all_handlers(scheme)
            .into_iter()
            .find(|h| !h.eq_ignore_ascii_case(APP_IDENTIFIER))
            .ok_or_else(|| "preferences.protocols-no-other-client".to_string())?
    };
    let scheme_cf = CFString::new(scheme);
    let target_cf = CFString::new(&target);
    // SAFETY: both CFStrings remain alive for the duration of the call
    let status = unsafe {
        LSSetDefaultHandlerForURLScheme(
            scheme_cf.as_concrete_TypeRef(),
            target_cf.as_concrete_TypeRef(),
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("LaunchServices refused change ({status})"))
    }
}
