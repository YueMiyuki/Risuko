#[path = "preferences/mod.rs"]
mod inner;

pub use inner::{
    classify_preference_effect, PreferenceApplyEffect, PreferencesCallbacks, PreferencesView,
};
