use std::os::raw::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};

use jni::errors::LogErrorAndDefault;
use jni::objects::{Global, JClass, JObject, JString};
use jni::sys::{jboolean, jint, jstring, JNI_VERSION_1_6};
use jni::{jni_sig, jni_str, Env, EnvUnowned, JValue, JavaVM};
use risuko_core::RisukoCore;
use serde_json::{json, Value};

use crate::Call;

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

fn wake(core: &Arc<RisukoCore>, is_opened: bool) {
    let core = core.clone();
    core.runtime_handle().spawn(async move {
        if let Err(error) = core.wake(is_opened).await {
            tracing::error!("Android engine start failed: {error}");
        }
    });
}

fn boot(
    files_dir: String,
    cache_dir: String,
    download_dir: String,
) -> Result<Arc<RisukoCore>, String> {
    let download_dir = (!download_dir.is_empty()).then(|| PathBuf::from(download_dir));
    let core = RisukoCore::boot_android_with_default_dir(
        files_dir.into(),
        cache_dir.into(),
        download_dir,
    )?;
    let mut events = core.subscribe();
    core.runtime_handle().spawn(async move {
        while let Some(event) = events.recv().await {
            if let Ok(text) = serde_json::to_string(&event) {
                emit_core_event_to_kotlin(&text);
            }
        }
    });
    Ok(core)
}

fn answer_text(answer: Result<Value, String>) -> String {
    match answer {
        Ok(value) => json!({ "ok": value }).to_string(),
        Err(error) => json!({ "err": error }).to_string(),
    }
}

fn run_call(request: &str) -> Result<Value, String> {
    let core = CORE.get().ok_or("RisukoCore not initialized")?;
    let mut call: Call = serde_json::from_str(request).map_err(|error| error.to_string())?;
    for path in call.paths_mut().into_iter().flatten() {
        *path = stage_content_uri(path)?;
    }
    core.runtime_handle().block_on(call.run(core))
}

#[no_mangle]
pub extern "system" fn Java_app_risuko_mobile_bridge_RisukoBridge_nativeInit<'local>(
    mut env: EnvUnowned<'local>,
    class: JClass<'local>,
    app_context: JObject<'local>,
    files_dir: JString<'local>,
    cache_dir: JString<'local>,
    download_dir: JString<'local>,
    is_opened: jboolean,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        init_android_runtime(env, &class, app_context);
        let files_dir = files_dir.try_to_string(env)?;
        let cache_dir = cache_dir.try_to_string(env)?;
        let download_dir = match download_dir.is_null() {
            true => String::new(),
            false => download_dir.try_to_string(env)?,
        };
        let core = match CORE.get() {
            Some(core) => Ok(core),
            None => boot(files_dir, cache_dir, download_dir).map(|core| CORE.get_or_init(|| core)),
        };
        let answer = core.map(|core| {
            wake(core, is_opened);
            Value::Null
        });
        env.new_string(answer_text(answer))
            .map(|text| text.into_raw())
    })
    .resolve::<LogErrorAndDefault>()
}

#[no_mangle]
pub extern "system" fn Java_app_risuko_mobile_bridge_RisukoBridge_nativeCall<'local>(
    mut env: EnvUnowned<'local>,
    _class: JClass<'local>,
    request: JString<'local>,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        let request = request.try_to_string(env)?;
        let answer = run_call(&request);
        if env.exception_check() {
            env.exception_clear();
        }
        env.new_string(answer_text(answer))
            .map(|text| text.into_raw())
    })
    .resolve::<LogErrorAndDefault>()
}
