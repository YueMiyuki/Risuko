use std::collections::HashMap;
use std::os::raw::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once, OnceLock};

use jni::errors::LogErrorAndDefault;
use jni::objects::{Global, JClass, JObject, JString};
use jni::sys::{jint, jstring, JNI_VERSION_1_6};
use jni::{jni_sig, jni_str, Env, EnvUnowned, JValue, JavaVM};
use risuko_core::RisukoCore;
use serde_json::{json, Value};

use crate::dispatch::dispatch_call;

static JAVA_VM: OnceLock<JavaVM> = OnceLock::new();
static ANDROID_RUNTIME_INIT: Once = Once::new();
static APP_CONTEXT: OnceLock<Global<JObject<'static>>> = OnceLock::new();
static BRIDGE_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();
static MAIN_ACTIVITY_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();
static CORE: OnceLock<Arc<RisukoCore>> = OnceLock::new();
static DIR_PICKERS: OnceLock<Mutex<HashMap<String, tokio::sync::oneshot::Sender<Option<String>>>>> =
    OnceLock::new();

#[no_mangle]
pub extern "system" fn JNI_OnLoad(vm: *mut jni::sys::JavaVM, _: *mut c_void) -> jint {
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
        if let Ok(cls) = env.find_class(jni_str!("app/risuko/mobile/MainActivity")) {
            if let Ok(global_cls) = env.new_global_ref(&cls) {
                let _ = MAIN_ACTIVITY_CLASS.set(global_cls);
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
    let _ = rustls_platform_verifier::android::init_with_env(env, app_context);
}

fn emit_core_event_to_kotlin(event_json: &str) {
    let (Some(vm), Some(cls)) = (JAVA_VM.get(), BRIDGE_CLASS.get()) else {
        return;
    };
    let _ = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let payload = env.new_string(event_json)?;
        env.call_static_method(
            cls,
            jni_str!("onCoreEvent"),
            jni_sig!("(Ljava/lang/String;)V"),
            &[JValue::Object(&payload)],
        )?;
        Ok(())
    });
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
    let outcome = env.with_env(|env| -> jni::errors::Result<String> {
        init_android_runtime(env, &class, app_context);
        let files = files_dir.try_to_string(env)?;
        let cache = cache_dir.try_to_string(env)?;
        let dl_dir = default_download_dir.try_to_string(env).unwrap_or_default();

        if let Some(existing) = CORE.get() {
            let _ = existing;
            return Ok(json!({ "ok": true, "alreadyInitialized": true }).to_string());
        }

        let core = match RisukoCore::boot_android(PathBuf::from(files), PathBuf::from(cache)) {
            Ok(c) => c,
            Err(e) => return Ok(json!({ "err": e }).to_string()),
        };

        if !dl_dir.is_empty() {
            let c_dir = core.clone();
            let dir_val = dl_dir.clone();
            core.runtime_handle().block_on(async move {
                let current_dir = c_dir
                    .get_config()
                    .ok()
                    .and_then(|v| v.get("dir").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default();
                if current_dir.is_empty() {
                    let _ = c_dir.save_preference(json!({ "dir": dir_val }), true).await;
                }
            });
        }

        let mut rx = core.subscribe();
        core.runtime_handle().spawn(async move {
            while let Ok(ev) = rx.recv().await {
                if let Ok(text) = serde_json::to_string(&ev) {
                    emit_core_event_to_kotlin(&text);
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
        Ok(json!({ "ok": true }).to_string())
    });

    match outcome.resolve::<LogErrorAndDefault>() {
        s if !s.is_empty() => env
            .with_env(|env| env.new_string(&s).map(|js| js.into_raw()))
            .resolve::<LogErrorAndDefault>(),
        _ => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "system" fn Java_app_risuko_mobile_bridge_RisukoBridge_nativeCall<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    method: JString<'local>,
    params_json: JString<'local>,
) -> jstring {
    let response_str = env
        .with_env(|env| -> jni::errors::Result<String> {
            let method_str = method.try_to_string(env)?;
            let params_str = params_json.try_to_string(env)?;
            let Some(core) = CORE.get().cloned() else {
                return Ok(json!({ "err": "RisukoCore not initialized" }).to_string());
            };
            let parsed_params: Value =
                serde_json::from_str(&params_str).unwrap_or_else(|_| json!({}));

            let effective_params = if matches!(
                method_str.as_str(),
                "share_start_send" | "add_torrent_files" | "add_nzb_files" | "add_metalink_files"
            ) {
                stage_paths_param(parsed_params)
            } else {
                parsed_params
            };

            let result = core
                .runtime_handle()
                .block_on(async move { dispatch_call(&core, &method_str, effective_params).await });
            let out = match result {
                Ok(val) => json!({ "ok": val }),
                Err(err) => json!({ "err": err }),
            };
            Ok(out.to_string())
        })
        .resolve::<LogErrorAndDefault>();

    env.with_env(|env| env.new_string(&response_str).map(|js| js.into_raw()))
        .resolve::<LogErrorAndDefault>()
}

fn stage_paths_param(mut params: Value) -> Value {
    if let Some(arr) = params.get_mut("paths").and_then(Value::as_array_mut) {
        for item in arr.iter_mut() {
            if let Some(s) = item.as_str() {
                if let Ok(staged) = stage_content_uri(s) {
                    *item = Value::String(staged);
                }
            }
        }
    }
    params
}

#[no_mangle]
pub extern "system" fn Java_app_risuko_mobile_MainActivity_nativeOnDirectoryPicked<'local>(
    mut env: EnvUnowned<'local>,
    _activity: JObject<'local>,
    request_id: JString<'local>,
    uri: JString<'local>,
) {
    env.with_env(|env| -> jni::errors::Result<()> {
        let req_id = request_id.try_to_string(env).unwrap_or_default();
        if req_id.is_empty() {
            return Ok(());
        }
        let picked = uri.try_to_string(env).ok();
        let map = DIR_PICKERS.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(mut pending) = map.lock() {
            if let Some(tx) = pending.remove(&req_id) {
                let _ = tx.send(picked);
            }
        }
        Ok(())
    })
    .resolve::<LogErrorAndDefault>();
}
