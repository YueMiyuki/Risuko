use std::os::raw::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};

use jni::errors::LogErrorAndDefault;
use jni::objects::{Global, JClass, JObject, JString};
use jni::sys::{jint, jstring, JNI_VERSION_1_6};
use jni::{jni_sig, jni_str, Env, EnvUnowned, JValue, JavaVM};
use risuko_core::RisukoCore;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use crate::dispatch::dispatch_call;

static JAVA_VM: OnceLock<JavaVM> = OnceLock::new();
static ANDROID_RUNTIME_INIT: Once = Once::new();
static APP_CONTEXT: OnceLock<Global<JObject<'static>>> = OnceLock::new();
static BRIDGE_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();
static MAIN_ACTIVITY_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();
static CORE: OnceLock<Arc<RisukoCore>> = OnceLock::new();

#[no_mangle]
#[allow(clippy::missing_safety_doc)]
pub unsafe extern "system" fn JNI_OnLoad(vm: *mut jni::sys::JavaVM, _: *mut c_void) -> jint {
    // SAFETY: Android passes a valid process-lifetime JavaVM pointer
    let vm = unsafe { JavaVM::from_raw(vm) };
    let _ = JAVA_VM.set(vm);
    JNI_VERSION_1_6
}

fn init_android_runtime<'local>(
    env: &mut Env<'local>,
    bridge_class: &JClass<'local>,
    app_context: JObject<'local>,
) {
    if BRIDGE_CLASS.get().is_none() {
        if let Ok(global_cls) = env.new_global_ref(bridge_class) {
            let _ = BRIDGE_CLASS.set(global_cls);
        }
    }
    if MAIN_ACTIVITY_CLASS.get().is_none() {
        match env.find_class(jni_str!("app/risuko/mobile/MainActivity")) {
            Ok(cls) => {
                if let Ok(global_cls) = env.new_global_ref(&cls) {
                    let _ = MAIN_ACTIVITY_CLASS.set(global_cls);
                }
            }
            Err(err) => {
                tracing::warn!("failed to cache MainActivity class: {err}");
                if env.exception_check() {
                    env.exception_clear();
                }
            }
        }
    }
    if APP_CONTEXT.get().is_none() {
        if let Ok(global_ctx) = env.new_global_ref(&app_context) {
            let _ = APP_CONTEXT.set(global_ctx);
        }
    }
    ANDROID_RUNTIME_INIT.call_once(|| {
        if let (Some(vm), Some(ctx)) = (JAVA_VM.get(), APP_CONTEXT.get()) {
            // SAFETY: JavaVM and OnceLock GlobalRef remain valid for the lifetime of the process
            unsafe {
                ndk_context::initialize_android_context(
                    vm.get_raw().cast::<c_void>(),
                    ctx.as_raw().cast::<c_void>(),
                );
            }
        }
    });
    if let Err(err) = rustls_platform_verifier::android::init_with_env(env, app_context) {
        tracing::warn!("rustls platform verifier init failed: {err}");
        if env.exception_check() {
            env.exception_clear();
        }
    }
}

fn emit_core_event_to_kotlin(event_json: &str) {
    let (Some(vm), Some(cls)) = (JAVA_VM.get(), BRIDGE_CLASS.get()) else {
        return;
    };
    if let Err(err) = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let payload = env.new_string(event_json)?;
        env.call_static_method(
            cls,
            jni_str!("onCoreEvent"),
            jni_sig!("(Ljava/lang/String;)V"),
            &[JValue::Object(&payload)],
        )?;
        Ok(())
    }) {
        tracing::warn!("emit_core_event_to_kotlin failed: {err}");
    }
}

fn main_activity_class<'local>(env: &mut Env<'local>) -> jni::errors::Result<JClass<'local>> {
    env.find_class(jni_str!("app/risuko/mobile/MainActivity"))
}

pub fn stage_content_uri(uri: &str) -> Result<String, String> {
    if !uri.starts_with("content://") {
        return Ok(uri.to_string());
    }
    let vm = JAVA_VM.get().ok_or("JavaVM not initialized")?;
    let staged = vm
        .attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
            let s = env.new_string(uri)?;
            let val = if let Some(cls) = MAIN_ACTIVITY_CLASS.get() {
                env.call_static_method(
                    cls,
                    jni_str!("stageContentUri"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                    &[JValue::Object(&s)],
                )?
                .l()?
            } else {
                let cls = main_activity_class(env)?;
                env.call_static_method(
                    &cls,
                    jni_str!("stageContentUri"),
                    jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                    &[JValue::Object(&s)],
                )?
                .l()?
            };
            if val.is_null() {
                return Ok(None);
            }
            let js = JString::cast_local(env, val)?;
            Ok(Some(js.try_to_string(env)?))
        })
        .map_err(|e| format!("stageContentUri: {e}"))?;
    staged.ok_or_else(|| format!("failed to stage content URI: {uri}"))
}

#[no_mangle]
pub extern "system" fn Java_app_risuko_mobile_bridge_RisukoBridge_nativeInit<'local>(
    mut env: EnvUnowned<'local>,
    class: JClass<'local>,
    app_context: JObject<'local>,
    files_dir: JString<'local>,
    cache_dir: JString<'local>,
    default_download_dir: JString<'local>,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        init_android_runtime(env, &class, app_context);
        let files = files_dir.try_to_string(env)?;
        let cache = cache_dir.try_to_string(env)?;
        let dl_dir = if default_download_dir.is_null() {
            String::new()
        } else {
            default_download_dir.try_to_string(env)?
        };

        if CORE.get().is_some() {
            return env
                .new_string(json!({ "ok": true, "alreadyInitialized": true }).to_string())
                .map(|js| js.into_raw());
        }

        let default_dir = (!dl_dir.is_empty()).then(|| PathBuf::from(dl_dir));
        let core = match RisukoCore::boot_android_with_default_dir(
            PathBuf::from(files),
            PathBuf::from(cache),
            default_dir,
        ) {
            Ok(c) => c,
            Err(e) => {
                return env
                    .new_string(json!({ "err": e }).to_string())
                    .map(|js| js.into_raw());
            }
        };

        let mut rx = core.subscribe();
        core.runtime_handle().spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => {
                        if let Ok(text) = serde_json::to_string(&ev) {
                            emit_core_event_to_kotlin(&text);
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        tracing::warn!("Android core event channel lagged by {n} events");
                        emit_core_event_to_kotlin(r#"{"kind":"task-list-changed"}"#);
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        });

        let start_core = core.clone();
        core.runtime_handle().spawn(async move {
            if let Err(err) = start_core.start_engine().await {
                tracing::error!("Android engine start failed: {err}");
            }
        });

        let _ = CORE.set(core);
        env.new_string(json!({ "ok": true }).to_string())
            .map(|js| js.into_raw())
    })
    .resolve::<LogErrorAndDefault>()
}

#[no_mangle]
pub extern "system" fn Java_app_risuko_mobile_bridge_RisukoBridge_nativeCall<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    method: JString<'local>,
    params_json: JString<'local>,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        let method_str = method.try_to_string(env)?;
        let params_str = params_json.try_to_string(env)?;
        let Some(core) = CORE.get().cloned() else {
            return env
                .new_string(json!({ "err": "RisukoCore not initialized" }).to_string())
                .map(|js| js.into_raw());
        };
        let parsed_params: Value = serde_json::from_str(&params_str).unwrap_or_else(|_| json!({}));

        let effective_params = match method_str.as_str() {
            "share_start_send" | "add_torrent_files" | "add_nzb_files" | "add_metalink_files" => {
                match stage_paths_param(parsed_params) {
                    Ok(p) => p,
                    Err(err) => {
                        if env.exception_check() {
                            env.exception_clear();
                        }
                        return env
                            .new_string(json!({ "err": err }).to_string())
                            .map(|js| js.into_raw());
                    }
                }
            }
            "resolve_torrent_path" | "inspect_torrent_source" => {
                match stage_single_path_param(parsed_params, "path") {
                    Ok(p) => p,
                    Err(err) => {
                        if env.exception_check() {
                            env.exception_clear();
                        }
                        return env
                            .new_string(json!({ "err": err }).to_string())
                            .map(|js| js.into_raw());
                    }
                }
            }
            "create_torrent" => match stage_create_torrent_param(parsed_params) {
                Ok(p) => p,
                Err(err) => {
                    if env.exception_check() {
                        env.exception_clear();
                    }
                    return env
                        .new_string(json!({ "err": err }).to_string())
                        .map(|js| js.into_raw());
                }
            },
            _ => parsed_params,
        };

        let result = core
            .runtime_handle()
            .block_on(async move { dispatch_call(&core, &method_str, effective_params).await });
        let out = match result {
            Ok(val) => json!({ "ok": val }),
            Err(err) => json!({ "err": err }),
        };
        env.new_string(out.to_string()).map(|js| js.into_raw())
    })
    .resolve::<LogErrorAndDefault>()
}

fn stage_paths_param(mut params: Value) -> Result<Value, String> {
    if let Some(arr) = params.get_mut("paths").and_then(Value::as_array_mut) {
        for item in arr.iter_mut() {
            if let Some(s) = item.as_str() {
                let staged = stage_content_uri(s)?;
                *item = Value::String(staged);
            }
        }
    }
    Ok(params)
}

fn stage_single_path_param(mut params: Value, key: &str) -> Result<Value, String> {
    if let Some(slot) = params.get_mut(key) {
        if let Some(s) = slot.as_str() {
            let staged = stage_content_uri(s)?;
            *slot = Value::String(staged);
        }
    }
    Ok(params)
}

fn stage_create_torrent_param(mut params: Value) -> Result<Value, String> {
    if let Some(req) = params.get_mut("request") {
        if let Some(slot) = req.get_mut("path") {
            if let Some(s) = slot.as_str() {
                let staged = stage_content_uri(s)?;
                *slot = Value::String(staged);
            }
        }
    }
    stage_single_path_param(params, "path")
}
