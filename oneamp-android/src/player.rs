//! `org.oneamp.OneAmpPlayer`: the engine, whose output the host pulls.

pub mod fd;
mod jni_access;
pub mod wire;

use crate::{get_string, throw};
use jni::JNIEnv;
use jni::objects::{JClass, JFloatArray, JObject, JString};
use jni::sys::{jint, jlong, jstring};
use oneamp_core::output::OutputFault;
use oneamp_core::output::pull::{PullConfig, PullHandle, pull_output};
use oneamp_core::{AudioEngine, EngineConfig, OutputPolicy};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn new_string(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|j| j.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

struct PlayerHandle {
    engine: AudioEngine,
    output: PullHandle,
    channels: usize,
    /// Render scratch; `try_lock` on the audio thread, never waits.
    scratch: Mutex<Vec<f32>>,
    vm: Arc<jni::JavaVM>,
    access: Option<jni::objects::GlobalRef>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PlayerConfig {
    sample_rate: u32,
    channels: u16,
    preload_lead_ms: u64,
    event_capacity: usize,
}

impl Default for PlayerConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            preload_lead_ms: 10_000,
            event_capacity: 256,
        }
    }
}

/// # Safety
/// `h` is 0 or a live handle from `nativeCreate`.
unsafe fn player<'a>(h: jlong) -> Option<&'a PlayerHandle> {
    // SAFETY: per the contract above.
    unsafe { (h as *const PlayerHandle).as_ref() }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpPlayer_nativeCreate(
    mut env: JNIEnv,
    _: JClass,
    config: JString,
    access_callback: JObject,
) -> jlong {
    let json = get_string(&mut env, &config).unwrap_or_default();
    let cfg: PlayerConfig = match serde_json::from_str(if json.is_empty() { "{}" } else { &json }) {
        Ok(c) => c,
        Err(e) => {
            throw(
                &mut env,
                "java/lang/IllegalArgumentException",
                &e.to_string(),
            );
            return 0;
        }
    };
    let vm = match env.get_java_vm() {
        Ok(vm) => Arc::new(vm),
        Err(e) => {
            throw(&mut env, "java/lang/IllegalStateException", &e.to_string());
            return 0;
        }
    };
    let access = if access_callback.is_null() {
        None
    } else {
        match env.new_global_ref(&access_callback) {
            Ok(callback) => Some(callback),
            Err(e) => {
                throw(&mut env, "java/lang/IllegalStateException", &e.to_string());
                return 0;
            }
        }
    };
    // The host's audio track runs at one format: everything is
    // converted to it, so transitions never need a new track.
    let (backend, output) = pull_output(PullConfig {
        device_format: Some((cfg.sample_rate, cfg.channels)),
    });
    let engine = AudioEngine::with_backend(
        Box::new(backend),
        EngineConfig {
            output_policy: OutputPolicy::Fixed {
                sample_rate: cfg.sample_rate,
                channels: cfg.channels,
            },
            preload_lead: Duration::from_millis(cfg.preload_lead_ms),
            event_capacity: cfg.event_capacity,
            ..Default::default()
        },
    );
    match engine {
        Ok(engine) => Box::into_raw(Box::new(PlayerHandle {
            engine,
            output,
            channels: usize::from(cfg.channels.max(1)),
            scratch: Mutex::new(vec![0.0; 8192 * usize::from(cfg.channels.max(1))]),
            vm,
            access,
        })) as jlong,
        Err(e) => {
            throw(&mut env, "java/lang/IllegalStateException", &e.to_string());
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpPlayer_nativeDestroy(_: JNIEnv, _: JClass, h: jlong) {
    if h != 0 {
        // SAFETY: Kotlin calls this once, after every other call returned.
        // Dropping the engine stops its thread and every worker.
        drop(unsafe { Box::from_raw(h as *mut PlayerHandle) });
    }
}

/// Queue a JSON command; returns its id (> 0). Invalid commands throw
/// `IllegalArgumentException`; a full queue returns -1.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpPlayer_nativeSend(
    mut env: JNIEnv,
    _: JClass,
    h: jlong,
    command: JString,
) -> jlong {
    // SAFETY: handle contract (module docs).
    let Some(p) = (unsafe { player(h) }) else {
        throw(&mut env, "java/lang/IllegalStateException", "player closed");
        return 0;
    };
    let Some(json) = get_string(&mut env, &command) else {
        return 0;
    };
    let factory = |media_id: &str| -> Option<Box<dyn oneamp_core::AccessProvider>> {
        let callback = p.access.clone()?;
        Some(Box::new(jni_access::JniAccess {
            vm: p.vm.clone(),
            callback,
            media_id: media_id.to_string(),
        }))
    };
    match wire::parse_command(&json, &factory) {
        Ok(cmd) => match p.engine.send(cmd) {
            Ok(id) => id.0 as jlong,
            Err(_) => -1,
        },
        Err(e) => {
            throw(&mut env, "java/lang/IllegalArgumentException", &e.message);
            0
        }
    }
}

/// Next event as JSON, waiting up to `timeout_ms`; null when none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpPlayer_nativePollEvent(
    mut env: JNIEnv,
    _: JClass,
    h: jlong,
    timeout_ms: jlong,
) -> jstring {
    // SAFETY: handle contract (module docs).
    let Some(p) = (unsafe { player(h) }) else {
        return std::ptr::null_mut();
    };
    match p
        .engine
        .recv_event_timeout(Duration::from_millis(timeout_ms.max(0) as u64))
    {
        Some(e) => new_string(&mut env, &wire::event_json(&e).to_string()),
        None => std::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpPlayer_nativeSnapshot(
    mut env: JNIEnv,
    _: JClass,
    h: jlong,
) -> jstring {
    // SAFETY: handle contract (module docs).
    let Some(p) = (unsafe { player(h) }) else {
        return std::ptr::null_mut();
    };
    let s = wire::snapshot_json(&p.engine.snapshot()).to_string();
    new_string(&mut env, &s)
}

/// Fill `buffer` with `frames` interleaved frames for the host's audio
/// track; returns the frames carrying audio (the rest is silence).
/// Never blocks.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpPlayer_nativeRender(
    env: JNIEnv,
    _: JClass,
    h: jlong,
    buffer: JFloatArray,
    frames: jint,
) -> jint {
    // SAFETY: handle contract (module docs).
    let Some(p) = (unsafe { player(h) }) else {
        return 0;
    };
    let Ok(mut scratch) = p.scratch.try_lock() else {
        return 0;
    };
    let n = (frames.max(0) as usize * p.channels).min(scratch.len());
    let real = p.output.render(&mut scratch[..n]);
    let _ = env.set_float_array_region(&buffer, 0, &scratch[..n]);
    real as jint
}

/// The host's measured output latency (AudioTrack timestamps).
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpPlayer_nativeSetOutputLatency(
    _: JNIEnv,
    _: JClass,
    h: jlong,
    nanos: jlong,
) {
    // SAFETY: handle contract (module docs).
    if let Some(p) = unsafe { player(h) } {
        p.output
            .set_latency(Duration::from_nanos(nanos.max(0) as u64));
    }
}

/// Audio route changed (headphones unplugged, Bluetooth): the engine
/// rebuilds its output and resumes from the audible position.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpPlayer_nativeReportRouteChange(
    _: JNIEnv,
    _: JClass,
    h: jlong,
) {
    // SAFETY: handle contract (module docs).
    if let Some(p) = unsafe { player(h) } {
        p.output.report_fault(OutputFault::RouteChanged);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpPlayer_nativeProtocolVersion(
    _: JNIEnv,
    _: JClass,
) -> jint {
    wire::PROTOCOL_VERSION as jint
}
