use jni::objects::{JClass, JString};
use jni::sys::{jint, jstring};
use jni::JNIEnv;
use std::sync::Once;

static TRACING_INIT: Once = Once::new();

fn init_tracing() {
    TRACING_INIT.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            )
            .with_ansi(false)
            .try_init();
    });
}

#[no_mangle]
pub extern "system" fn Java_dev_agentengine_host_AgentForegroundService_nativeStartEngine(
    mut env: JNIEnv,
    _class: JClass,
    config_json: JString,
    keepalive_fd: jint,
) -> jstring {
    init_tracing();

    let json_str: String = match env.get_string(&config_json) {
        Ok(s) => s.into(),
        Err(e) => {
            let _ = env.throw_new("java/lang/IllegalArgumentException", format!("invalid configJson: {e}"));
            return std::ptr::null_mut();
        }
    };

    let config: crate::EngineConfig = if json_str.trim().is_empty() {
        crate::EngineConfig::default()
    } else {
        match serde_json::from_str(&json_str) {
            Ok(c) => c,
            Err(e) => {
                let _ = env.throw_new("java/lang/IllegalArgumentException", format!("malformed config JSON: {e}"));
                return std::ptr::null_mut();
            }
        }
    };

    let fd = if keepalive_fd >= 0 {
        Some(keepalive_fd as i32)
    } else {
        None
    };

    match crate::start_engine(config, fd) {
        Ok(port_and_password) => match env.new_string(port_and_password) {
            Ok(s) => s.into_raw(),
            Err(e) => {
                let _ = env.throw_new("java/lang/RuntimeException", format!("failed to allocate jstring: {e}"));
                std::ptr::null_mut()
            }
        },
        Err(e) => {
            tracing::error!(error = %e, "nativeStartEngine failed");
            let _ = env.throw_new("java/lang/RuntimeException", e);
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_agentengine_host_AgentForegroundService_nativeOnNetworkChanged(
    _env: JNIEnv,
    _class: JClass,
) {
    if let Err(e) = crate::on_network_changed() {
        tracing::warn!(error = %e, "nativeOnNetworkChanged failed");
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_agentengine_host_AgentForegroundService_nativePurgeMemory(
    _env: JNIEnv,
    _class: JClass,
) {
    let rc = crate::purge_memory();
    tracing::debug!(rc, "nativePurgeMemory completed");
}
