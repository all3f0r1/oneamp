//! Kotlin/JNI bridge: `org.oneamp.OneAmpProcessor` (PCM chain over the
//! host's blocks) and, with the feature `player`, `org.oneamp.OneAmpPlayer`
//! (the full engine, whose output the host pulls into `AudioTrack`/AAudio).
//!
//! Lifetimes: each Kotlin object owns one native handle (a `jlong`),
//! created by `nativeCreate` and released by `nativeDestroy` (Kotlin's
//! `close()`). Kotlin guarantees no call after `close()` and no `close()`
//! during a call (see the Kotlin wrappers' locks). Buffers are Java
//! arrays or direct `ByteBuffer`s owned by Kotlin; native code only
//! borrows them for the duration of a call.
//!
//! Errors: invalid input raises `IllegalArgumentException`, a bad
//! handle `IllegalStateException`; playback outcomes are events.

#[cfg(feature = "player")]
pub mod player;

use jni::JNIEnv;
use jni::objects::{JByteBuffer, JClass, JFloatArray, JString};
use jni::sys::{jboolean, jfloat, jint, jlong};
use oneamp_core::dsp::channels::ChannelLayout;
use oneamp_core::dsp::{DspParams, ListeningContext, MediaGain, Processor, ProcessorConfig};

fn throw(env: &mut JNIEnv, class: &str, msg: &str) {
    let _ = env.throw_new(class, msg);
}

fn get_string(env: &mut JNIEnv, s: &JString) -> Option<String> {
    env.get_string(s).ok().map(Into::into)
}

// ---------------------------------------------------------------------
// Processor

struct ProcessorHandle {
    processor: Processor,
    scratch: Vec<f32>,
    channels: usize,
}

/// # Safety
/// `h` is 0 or a handle from `nativeCreate` that Kotlin has not closed.
unsafe fn processor<'a>(h: jlong) -> Option<&'a mut ProcessorHandle> {
    // SAFETY: per the contract above.
    unsafe { (h as *mut ProcessorHandle).as_mut() }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeCreate(
    mut env: JNIEnv,
    _: JClass,
    rate: jint,
    channels: jint,
    max_frames: jint,
) -> jlong {
    let layout = u16::try_from(channels)
        .ok()
        .and_then(ChannelLayout::default_for);
    let (Some(layout), Ok(rate)) = (layout, u32::try_from(rate)) else {
        throw(
            &mut env,
            "java/lang/IllegalArgumentException",
            "unsupported channel count or rate",
        );
        return 0;
    };
    match Processor::new(
        ProcessorConfig {
            sample_rate: rate,
            layout,
        },
        &DspParams::default(),
    ) {
        Ok(processor) => {
            let ch = usize::from(layout.channels());
            let frames = (max_frames.max(1) as usize).max(processor.latency_frames());
            Box::into_raw(Box::new(ProcessorHandle {
                processor,
                scratch: vec![0.0; frames * ch],
                channels: ch,
            })) as jlong
        }
        Err(e) => {
            throw(
                &mut env,
                "java/lang/IllegalArgumentException",
                &e.to_string(),
            );
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeDestroy(
    _: JNIEnv,
    _: JClass,
    h: jlong,
) {
    if h != 0 {
        // SAFETY: Kotlin calls this once, after every other call returned.
        drop(unsafe { Box::from_raw(h as *mut ProcessorHandle) });
    }
}

/// Process `frames` interleaved frames of `buffer` in place; returns
/// the output sample count. No allocation unless `frames` exceeds the
/// size given at creation.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeProcess(
    mut env: JNIEnv,
    _: JClass,
    h: jlong,
    buffer: JFloatArray,
    frames: jint,
) -> jint {
    // SAFETY: handle contract (module docs).
    let Some(p) = (unsafe { processor(h) }) else {
        throw(
            &mut env,
            "java/lang/IllegalStateException",
            "processor closed",
        );
        return 0;
    };
    let n = frames.max(0) as usize * p.channels;
    if p.scratch.len() < n {
        p.scratch.resize(n, 0.0);
    }
    if env
        .get_float_array_region(&buffer, 0, &mut p.scratch[..n])
        .is_err()
    {
        return 0;
    }
    let out = p.processor.process(&mut p.scratch[..n]);
    let _ = env.set_float_array_region(&buffer, 0, &p.scratch[..out]);
    out as jint
}

/// Same over a direct `ByteBuffer` of native-order `float`s (Media3's
/// `AudioProcessor` buffers): zero copy.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeProcessDirect(
    mut env: JNIEnv,
    _: JClass,
    h: jlong,
    buffer: JByteBuffer,
    frames: jint,
) -> jint {
    // SAFETY: handle contract (module docs).
    let Some(p) = (unsafe { processor(h) }) else {
        throw(
            &mut env,
            "java/lang/IllegalStateException",
            "processor closed",
        );
        return 0;
    };
    let (Ok(addr), Ok(cap)) = (
        env.get_direct_buffer_address(&buffer),
        env.get_direct_buffer_capacity(&buffer),
    ) else {
        throw(
            &mut env,
            "java/lang/IllegalArgumentException",
            "not a direct buffer",
        );
        return 0;
    };
    let n = (frames.max(0) as usize * p.channels).min(cap / 4);
    if addr.align_offset(std::mem::align_of::<f32>()) != 0 {
        throw(
            &mut env,
            "java/lang/IllegalArgumentException",
            "buffer not float-aligned",
        );
        return 0;
    }
    // SAFETY: a live direct buffer of at least `n` aligned floats, owned
    // by Kotlin for the duration of this call.
    let data = unsafe { std::slice::from_raw_parts_mut(addr as *mut f32, n) };
    p.processor.process(data) as jint
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeSetParams(
    mut env: JNIEnv,
    _: JClass,
    h: jlong,
    json: JString,
) {
    let Some(json) = get_string(&mut env, &json) else {
        return;
    };
    // SAFETY: handle contract (module docs).
    let Some(p) = (unsafe { processor(h) }) else {
        throw(
            &mut env,
            "java/lang/IllegalStateException",
            "processor closed",
        );
        return;
    };
    match serde_json::from_str::<DspParams>(&json) {
        Ok(params) => p.processor.set_params(&params),
        Err(e) => throw(
            &mut env,
            "java/lang/IllegalArgumentException",
            &e.to_string(),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeSetMediaGain(
    mut env: JNIEnv,
    _: JClass,
    h: jlong,
    track_db: jfloat,
    track_peak: jfloat,
    album_db: jfloat,
    album_peak: jfloat,
    context: jint,
) {
    // SAFETY: handle contract (module docs).
    let Some(p) = (unsafe { processor(h) }) else {
        throw(
            &mut env,
            "java/lang/IllegalStateException",
            "processor closed",
        );
        return;
    };
    let opt = |v: f32| v.is_finite().then_some(v);
    p.processor.set_media_gain(
        MediaGain {
            track_gain_db: opt(track_db),
            track_peak: opt(track_peak),
            album_gain_db: opt(album_db),
            album_peak: opt(album_peak),
        },
        match context {
            1 => ListeningContext::Album,
            2 => ListeningContext::Mixed,
            _ => ListeningContext::Unknown,
        },
    );
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeReset(_: JNIEnv, _: JClass, h: jlong) {
    // SAFETY: handle contract (module docs).
    if let Some(p) = unsafe { processor(h) } {
        p.processor.reset();
    }
}

/// End of stream: the held-back tail into `buffer`; returns its samples.
#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeFlush(
    env: JNIEnv,
    _: JClass,
    h: jlong,
    buffer: JFloatArray,
) -> jint {
    // SAFETY: handle contract (module docs).
    let Some(p) = (unsafe { processor(h) }) else {
        return 0;
    };
    let n = p.processor.flush(&mut p.scratch);
    let _ = env.set_float_array_region(&buffer, 0, &p.scratch[..n]);
    n as jint
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeLatencyFrames(
    _: JNIEnv,
    _: JClass,
    h: jlong,
) -> jint {
    // SAFETY: handle contract (module docs).
    unsafe { processor(h) }.map_or(0, |p| p.processor.latency_frames() as jint)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeOutputChannels(
    _: JNIEnv,
    _: JClass,
    h: jlong,
) -> jint {
    // SAFETY: handle contract (module docs).
    unsafe { processor(h) }.map_or(0, |p| jint::from(p.processor.output_channels()))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_org_oneamp_OneAmpProcessor_nativeIsBypassed(
    _: JNIEnv,
    _: JClass,
    h: jlong,
) -> jboolean {
    // SAFETY: handle contract (module docs).
    unsafe { processor(h) }.map_or(0, |p| u8::from(p.processor.is_bypassed()))
}
