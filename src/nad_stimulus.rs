//! Independent finite native sweep workflow. No operation runs on construction.
//! Hardware playback/cancellation remain unverified; callers must opt into playback.
use crate::nad_v2::{self, NativeDevice, NativeLogSweep, NativeOperationMode, RawCodec};
use anyhow::{anyhow, bail, ensure, Context, Result};
use bytes::Bytes;
use serde::Serialize;
use std::{
    f64::consts::PI,
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::time::Instant;
use tonic::{
    transport::{Channel, Endpoint},
    Request,
};

#[derive(Clone, Debug, Serialize)]
pub struct MeasurementPlan {
    pub speaker: u32,
    pub gain_db: f64,
    pub sweep: NativeLogSweep,
    pub sequence_seconds: f64,
    pub reference_note: String,
}

/// Build a plan from read-only metadata. This function sends nothing.
pub fn plan(device: &NativeDevice, speaker: u32) -> Result<MeasurementPlan> {
    ensure!(
        device.manufacturer == "NAD" && device.model == "M10" && device.speakers == 2,
        "Native measurement currently supports the two-speaker NAD M10 profile"
    );
    ensure!(speaker < device.speakers, "Speaker index is out of range");
    let m = device
        .measurement
        .as_ref()
        .context("Read amplifier measurement capabilities first")?;
    ensure!(
        !m.operation_mode.measure_enabled && !m.operation_mode.streaming_enabled,
        "Amplifier is already in a measurement or streaming session"
    );
    ensure!(
        m.stimuli
            .iter()
            .any(|s| s.kind == 3 && s.variant == 0 && !s.supports_override),
        "Amplifier does not advertise the expected built-in full-range sweep"
    );
    let sweep = m
        .log_sweeps
        .iter()
        .find(|s| s.variant == 0)
        .context("Full-range sweep metadata missing")?
        .clone();
    ensure!(
        sweep.sample_rate == 48000.
            && sweep.start_hz == 10.
            && sweep.end_hz == 24000.
            && sweep.samples == 240000
            && sweep.silence_samples == 24000
            && sweep.periods == 1
            && sweep.fade_out_tail_hz == 300.,
        "Native sweep differs from the recovered M10 waveform profile"
    );
    ensure!(
        m.gain_min_db <= -15.
            && m.gain_max_db >= -15.
            && m.gain_step_db > 0.
            && ((-15. - m.gain_min_db) / m.gain_step_db).fract().abs() < 1e-9,
        "Amplifier does not support the bounded -15 dB stimulus setting"
    );
    Ok(MeasurementPlan { speaker, gain_db: -15., sequence_seconds: 5.5, sweep,
        reference_note: "Independent reconstruction of the recovered sweep formula; device waveform and acoustic synchronization still require validation.".into() })
}

/// Original mathematical reconstruction; no proprietary waveform is embedded.
/// Silence follows the sweep. Absolute SPL and bit-exact firmware equivalence are not asserted.
pub fn reference(plan: &MeasurementPlan) -> Result<Vec<f32>> {
    let s = &plan.sweep;
    ensure!(
        s.samples == 240000
            && s.sample_rate == 48000.
            && s.start_hz == 10.
            && s.end_hz == 24000.
            && s.silence_samples == 24000
            && s.periods == 1
            && s.fade_out_tail_hz == 300.,
        "Unsupported native reference dimensions"
    );
    ensure!(
        plan.gain_db.is_finite() && plan.gain_db <= -15. && plan.gain_db >= -120.,
        "Invalid reference gain"
    );
    let n = s.samples as usize;
    let ratio = (s.end_hz as f64 / s.start_hz as f64).ln();
    let coefficient = 2. * PI * s.start_hz as f64 * n as f64 / (s.sample_rate as f64 * ratio);
    let growth = (ratio / (n - 1) as f64).exp();
    let fade_start = (n as f64 * ((s.end_hz as f64 - s.fade_out_tail_hz) / s.start_hz as f64).ln()
        / ratio)
        .round() as usize;
    let fade_count = n - fade_start;
    let scale = 10_f64.powf(plan.gain_db / 20.);
    let mut phase_factor = 1.;
    let mut output = Vec::with_capacity(n + s.silence_samples as usize);
    for i in 0..n {
        let envelope = if i >= fade_start {
            0.5 * (1.
                + (PI * (2 * (i - fade_start) + 1) as f64 / (2 * fade_count + 1) as f64).cos())
        } else {
            1.
        };
        output.push((scale * envelope * (coefficient * (phase_factor - 1.)).sin()) as f32);
        phase_factor *= growth;
    }
    output.resize(n + s.silence_samples as usize, 0.);
    Ok(output)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Method {
    ReadMode,
    ReadGain,
    SetMode,
    SetGain,
    Prepare,
}
// Keep time for restoration even if setup or streaming stalls. The microphone
// allows 90 s including 30 s inspection and 2 s connection establishment.
const READ: Duration = Duration::from_secs(4);
const CHANGE: Duration = Duration::from_secs(7);
const SETUP: Duration = Duration::from_secs(12);
const PLAYBACK: Duration = Duration::from_secs(14);
const SESSION: Duration = Duration::from_secs(57);
impl Method {
    fn limit(self) -> Duration {
        match self {
            Self::ReadMode | Self::ReadGain => READ,
            Self::SetMode | Self::SetGain | Self::Prepare => CHANGE,
        }
    }
    fn name(self) -> &'static str {
        self.path().rsplit('/').next().unwrap()
    }

    fn path(self) -> &'static str {
        match self {
            Self::ReadMode => "/dio.endpoint.EndpointDevice/GetOperationMode",
            Self::ReadGain => "/dio.endpoint.EndpointDevice/GetStimuliGain",
            Self::SetMode => "/dio.endpoint.EndpointDevice/SetOperationMode",
            Self::SetGain => "/dio.endpoint.EndpointDevice/SetStimuliGain",
            Self::Prepare => "/dio.endpoint.EndpointDevice/PrepareStimuli",
        }
    }
}
trait Control {
    async fn call(
        &mut self,
        method: Method,
        payload: Vec<u8>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>>;
    async fn play(&mut self, cancel: &AtomicBool) -> Result<()>;
}
struct Rpc {
    grpc: tonic::client::Grpc<Channel>,
}
impl Control for Rpc {
    async fn call(
        &mut self,
        method: Method,
        payload: Vec<u8>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>> {
        self.grpc.ready().await?;
        if let Some(cancel) = cancel {
            check_cancel(cancel)?;
        }
        let mut req = Request::new(Bytes::from(payload));
        req.set_timeout(method.limit() - Duration::from_secs(1));
        let r = self
            .grpc
            .unary(
                req,
                tonic::codegen::http::uri::PathAndQuery::from_static(method.path()),
                RawCodec,
            )
            .await?;
        nad_v2::require_success_status(
            r.metadata()
                .get("grpc-status")
                .map(|s| s.to_str())
                .transpose()?,
        )?;
        Ok(r.into_inner().to_vec())
    }
    async fn play(&mut self, cancel: &AtomicBool) -> Result<()> {
        let r = cancellable(
            async {
                self.grpc.ready().await?;
                check_cancel(cancel)?;
                let mut req = Request::new(Bytes::new());
                req.set_timeout(PLAYBACK);
                Ok(self
                    .grpc
                    .server_streaming(
                        req,
                        tonic::codegen::http::uri::PathAndQuery::from_static(
                            "/dio.endpoint.EndpointDevice/StartStimuli",
                        ),
                        RawCodec,
                    )
                    .await?)
            },
            cancel,
            PLAYBACK,
        )
        .await
        .context("waiting for the M10 to open the progress stream")?;
        let initial_status = r
            .metadata()
            .get("grpc-status")
            .map(|s| s.to_str().map(str::to_owned))
            .transpose()?;
        let mut stream = r.into_inner();
        let mut messages = 0;
        loop {
            // Keep one read pending while polling Stop. A new message resets the
            // idle timer, never the absolute limit imposed by run().
            let next = cancellable(
                async { Ok(stream.message().await?) },
                cancel,
                Duration::from_secs(10),
            )
            .await
            .with_context(|| format!("waiting for M10 progress (updates received: {messages})"))?;
            match next {
                None => {
                    let trailers = stream
                        .trailers()
                        .await
                        .context("reading final M10 playback status")?;
                    let status = trailers
                        .as_ref()
                        .and_then(|m| m.get("grpc-status"))
                        .map(|s| s.to_str())
                        .transpose()?;
                    nad_v2::require_success_status(status.or(if messages == 0 {
                        initial_status.as_deref()
                    } else {
                        None
                    }))?;
                    return Ok(());
                }
                Some(value) => {
                    messages += 1;
                    ensure!(
                        value.len() <= 4096 && messages <= 256,
                        "Native progress stream exceeded bounds"
                    );
                }
            }
        }
    }
}
fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(
        !cancel.load(Ordering::Acquire),
        "Measurement cancelled; remote silence must be checked"
    );
    Ok(())
}
/// Keep one in-flight future alive across checks. Cancellation drops the request;
/// the caller must still perform bounded restoration after any uncertain write.
async fn cancellable<F: Future<Output = Result<T>>, T>(
    future: F,
    cancel: &AtomicBool,
    limit: Duration,
) -> Result<T> {
    let deadline = Instant::now() + limit;
    let mut future = std::pin::pin!(future);
    loop {
        check_cancel(cancel)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        ensure!(
            !remaining.is_zero(),
            "Native measurement request exceeded its deadline"
        );
        match tokio::time::timeout(remaining.min(Duration::from_millis(50)), future.as_mut()).await
        {
            Ok(result) => return result,
            Err(_) => continue,
        }
    }
}
fn mode_payload(mode: &NativeOperationMode) -> Vec<u8> {
    [
        mode.gain_enabled,
        mode.delay_enabled,
        mode.filtering_enabled,
        mode.measure_enabled,
        mode.streaming_enabled,
    ]
    .into_iter()
    .enumerate()
    .flat_map(|(i, v)| [((i + 1) * 8) as u8, u8::from(v)])
    .collect()
}
fn gain_payload(speaker: u32, gain: f64) -> Vec<u8> {
    let mut data = vec![8, speaker as u8, 17];
    data.extend_from_slice(&gain.to_le_bytes());
    data
}
fn read_gain(data: &[u8], speaker: u32) -> Result<f64> {
    // StimuliGain has only Index(int32) and gain(double). The generic bounded
    // decoder is shared with the metadata client, including omitted zero fields.
    nad_v2::parse_stimulus_gain(data, speaker)
}
// Bound and label the entire RPC, including readiness and the final status.
// Never retry a command that may already have reached the amplifier.
async fn command<C: Control>(
    c: &mut C,
    method: Method,
    payload: Vec<u8>,
    stage: &str,
    setup: Option<(&AtomicBool, Instant)>,
) -> Result<Vec<u8>> {
    let start = Instant::now();
    let result = if let Some((cancel, deadline)) = setup {
        let remaining = deadline.saturating_duration_since(start);
        cancellable(
            c.call(method, payload, Some(cancel)),
            cancel,
            method.limit().min(remaining),
        )
        .await
    } else {
        tokio::time::timeout(method.limit(), c.call(method, payload, None))
            .await
            .unwrap_or_else(|_| Err(anyhow!("M10 request timed out")))
    };
    result.with_context(|| {
        format!(
            "M10 {stage} · {} failed after {:.1}s",
            method.name(),
            start.elapsed().as_secs_f32()
        )
    })
}

async fn snapshot<C: Control>(
    c: &mut C,
    speaker: u32,
    stage: &str,
) -> Result<(NativeOperationMode, f64)> {
    let mode =
        nad_v2::parse_operation_mode(&command(c, Method::ReadMode, vec![], stage, None).await?)?;
    ensure!(
        !mode.measure_enabled && !mode.streaming_enabled,
        "M10 is in measurement or streaming mode"
    );
    let gain = read_gain(
        &command(c, Method::ReadGain, vec![8, speaker as u8], stage, None).await?,
        speaker,
    )?;
    ensure!(
        gain.is_finite() && (-200. ..=24.).contains(&gain),
        "Invalid saved speaker gain"
    );
    Ok((mode, gain))
}

async fn run<C: Control>(c: &mut C, p: &MeasurementPlan, cancel: &AtomicBool) -> Result<()> {
    let (mode_before, gain_before) = snapshot(c, p.speaker, "before measurement").await?;
    if cancel.load(Ordering::Relaxed) {
        bail!("Measurement cancelled before amplifier changes");
    }
    let active = NativeOperationMode {
        gain_enabled: false,
        delay_enabled: false,
        filtering_enabled: false,
        measure_enabled: true,
        streaming_enabled: false,
    };
    let result = async {
        let setup = Some((cancel, Instant::now() + SETUP));
        command(c, Method::SetMode, mode_payload(&active), "setup", setup).await?;
        command(
            c,
            Method::SetGain,
            gain_payload(p.speaker, p.gain_db),
            "setup",
            setup,
        )
        .await?;
        // Built-in LOG_SWEEP type3, variant0, one packed speaker, loop=false.
        command(
            c,
            Method::Prepare,
            vec![10, 2, 8, 3, 34, 1, p.speaker as u8],
            "setup",
            setup,
        )
        .await?;
        check_cancel(cancel)?;
        let started = Instant::now();
        cancellable(c.play(cancel), cancel, PLAYBACK)
            .await
            .with_context(|| {
                format!(
                    "M10 playback · StartStimuli failed after {:.1}s",
                    started.elapsed().as_secs_f32()
                )
            })
    }
    .await;

    // Try both restores even after an ambiguous write. Read back even when an
    // acknowledgement was lost, without hiding the original failure.
    let gain = command(
        c,
        Method::SetGain,
        gain_payload(p.speaker, gain_before),
        "restoring gain",
        None,
    )
    .await;
    let mode = command(
        c,
        Method::SetMode,
        mode_payload(&mode_before),
        "restoring mode",
        None,
    )
    .await;
    let verified = snapshot(c, p.speaker, "checking restoration")
        .await
        .and_then(|(after, after_gain)| {
            ensure!(
                mode_payload(&after) == mode_payload(&mode_before)
                    && (after_gain - gain_before).abs() < 1e-9,
                "M10 mode or stimulus gain differs from the saved value"
            );
            Ok(())
        });
    if gain.is_err() || mode.is_err() || verified.is_err() {
        let details = [result.err(), gain.err(), mode.err(), verified.err()]
            .into_iter()
            .flatten()
            .map(|e| format!("{e:#}"))
            .collect::<Vec<_>>()
            .join(". ");
        bail!("Amplifier restoration failed or was not acknowledged. Check the M10 before retrying. {details}");
    }
    result.context("M10 mode and stimulus gain verified restored")
}

/// Explicit playback action, intended to run after the microphone stream starts.
/// This is experimental until a bounded speaker test verifies playback and cleanup.
pub fn play_log_sweep(
    address: &str,
    port: u16,
    speaker: u32,
    cancel: Arc<AtomicBool>,
) -> Result<MeasurementPlan> {
    ensure!(
        !cancel.load(Ordering::Relaxed),
        "Measurement cancelled before amplifier access"
    );
    let device = nad_v2::inspect(address, port)?;
    let p = plan(&device, speaker)?;
    let ip = crate::device::address(address)?.ip();
    let url = format!("http://{}", std::net::SocketAddr::new(ip, port));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let channel = Endpoint::from_shared(url)?
            .connect_timeout(Duration::from_secs(2))
            .timeout(PLAYBACK)
            .connect()
            .await?;
        let mut c = Rpc {
            grpc: tonic::client::Grpc::new(channel)
                .max_encoding_message_size(1024 * 1024)
                .max_decoding_message_size(1024 * 1024),
        };
        tokio::time::timeout(SESSION, run(&mut c, &p, &cancel))
            .await
            .map_err(|_| anyhow!("M10 measurement timed out. Restoration unverified. Check the M10 before retrying"))?
    })?;
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancelled_public_playback_never_accesses_amplifier() {
        let error =
            play_log_sweep("must not access", 0, 0, Arc::new(AtomicBool::new(true))).unwrap_err();
        assert!(error
            .to_string()
            .contains("cancelled before amplifier access"));
    }
    fn original_mode() -> NativeOperationMode {
        NativeOperationMode {
            gain_enabled: true,
            delay_enabled: true,
            filtering_enabled: true,
            measure_enabled: false,
            streaming_enabled: false,
        }
    }
    fn example_plan() -> MeasurementPlan {
        MeasurementPlan {
            speaker: 1,
            gain_db: -15.,
            sequence_seconds: 5.5,
            sweep: NativeLogSweep {
                variant: 0,
                sample_rate: 48000.,
                start_hz: 10.,
                end_hz: 24000.,
                samples: 240000,
                silence_samples: 24000,
                periods: 1,
                fade_out_tail_hz: 300.,
            },
            reference_note: String::new(),
        }
    }
    struct Fake {
        mode: NativeOperationMode,
        gains: [f64; 2],
        events: Vec<String>,
        fail_at: Option<usize>,
        fail_play: bool,
        delay_at: Option<(usize, u64)>,
        playback_delay: u64,
        cancel_after: Option<(usize, Arc<AtomicBool>)>,
    }
    impl Fake {
        fn new() -> Self {
            Self {
                mode: original_mode(),
                gains: [-4., 0.],
                events: vec![],
                fail_at: None,
                fail_play: false,
                delay_at: None,
                playback_delay: 0,
                cancel_after: None,
            }
        }
    }
    impl Control for Fake {
        async fn call(
            &mut self,
            method: Method,
            payload: Vec<u8>,
            cancel: Option<&AtomicBool>,
        ) -> Result<Vec<u8>> {
            if let Some(cancel) = cancel {
                check_cancel(cancel)?;
            }
            self.events.push(format!("{method:?}"));
            let response = match method {
                Method::ReadMode => mode_payload(&self.mode),
                Method::ReadGain => {
                    gain_payload(payload[1] as u32, self.gains[payload[1] as usize])
                }
                Method::SetMode => {
                    self.mode = nad_v2::parse_operation_mode(&payload)?;
                    vec![]
                }
                Method::SetGain => {
                    let index = payload[1] as usize;
                    self.gains[index] = read_gain(&payload, index as u32)?;
                    vec![]
                }
                Method::Prepare => {
                    assert_eq!(payload, [10, 2, 8, 3, 34, 1, 1]);
                    vec![]
                }
            };
            if let Some((index, seconds)) = self.delay_at {
                if index == self.events.len() - 1 {
                    tokio::time::sleep(Duration::from_secs(seconds)).await;
                }
            }
            // Simulate an ambiguous failure after a setter already took effect.
            if let Some((index, cancel)) = &self.cancel_after {
                if *index == self.events.len() - 1 {
                    cancel.store(true, Ordering::Release);
                }
            }
            if self.fail_at == Some(self.events.len() - 1) {
                bail!("Injected RPC failure");
            }
            Ok(response)
        }
        async fn play(&mut self, _: &AtomicBool) -> Result<()> {
            self.events.push("Play".into());
            assert!(self.mode.measure_enabled && !self.mode.filtering_enabled);
            assert_eq!(self.gains, [-4., -15.]);
            if self.playback_delay != 0 {
                tokio::time::sleep(Duration::from_secs(self.playback_delay)).await;
            }
            if self.fail_play {
                bail!("Injected stream failure");
            }
            Ok(())
        }
    }
    #[tokio::test(start_paused = true)]
    async fn delayed_setup_and_playback_still_fit() {
        let mut f = Fake::new();
        f.delay_at = Some((4, 5));
        f.playback_delay = 9;
        run(&mut f, &example_plan(), &AtomicBool::new(false))
            .await
            .unwrap();
        assert_eq!(f.events.iter().filter(|e| *e == "Play").count(), 1);
        assert_eq!(f.gains, [-4., 0.]);
        assert_eq!(mode_payload(&f.mode), mode_payload(&original_mode()));
    }

    #[tokio::test(start_paused = true)]
    async fn deadline_reports_failed_command_without_replaying() {
        for (index, method) in [
            (2, "SetOperationMode"),
            (3, "SetStimuliGain"),
            (4, "PrepareStimuli"),
            (5, "StartStimuli"),
        ] {
            let mut f = Fake::new();
            f.delay_at = Some((index, 30));
            f.playback_delay = 30;
            let failure = run(&mut f, &example_plan(), &AtomicBool::new(false))
                .await
                .unwrap_err();
            let detail = format!("{failure:#}");
            assert!(
                detail.contains(method)
                    && detail.contains("verified restored")
                    && detail.contains("deadline"),
                "{detail}"
            );
            assert_eq!(
                f.events.iter().filter(|e| *e == "Play").count(),
                usize::from(index == 5)
            );
            assert_eq!(f.gains, [-4., 0.]);
            assert_eq!(mode_payload(&f.mode), mode_payload(&original_mode()));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn verification_failure_preserves_original_failure() {
        let mut f = Fake::new();
        f.fail_play = true;
        f.delay_at = Some((9, 20));
        let failure = run(&mut f, &example_plan(), &AtomicBool::new(false))
            .await
            .unwrap_err();
        let msg = format!("{failure:#}");
        assert!(
            msg.contains("StartStimuli")
                && msg.contains("GetStimuliGain")
                && msg.contains("Check the M10"),
            "{msg}"
        );
    }

    #[test]
    fn deadlines_leave_full_cleanup_and_recording_margin() {
        assert!(4 * READ + 2 * CHANGE + SETUP + PLAYBACK < SESSION);
        assert!(Duration::from_secs(30 + 2) + SESSION < Duration::from_secs(90));
    }

    fn exercise(fake: &mut Fake, cancel: bool) -> Result<()> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(run(fake, &example_plan(), &AtomicBool::new(cancel)))
    }
    #[test]
    fn finite_sequence_preserves_other_speaker_and_restores_all_mode_flags() {
        let mut f = Fake::new();
        exercise(&mut f, false).unwrap();
        assert_eq!(
            f.events,
            [
                "ReadMode", "ReadGain", "SetMode", "SetGain", "Prepare", "Play", "SetGain",
                "SetMode", "ReadMode", "ReadGain"
            ]
        );
        assert_eq!(f.gains, [-4., 0.]);
        assert_eq!(mode_payload(&f.mode), mode_payload(&original_mode()));
    }
    #[test]
    fn stream_failure_and_uncertain_setter_failure_restore_state() {
        let mut f = Fake::new();
        f.fail_play = true;
        assert!(exercise(&mut f, false).is_err());
        assert_eq!(f.gains, [-4., 0.]);
        assert_eq!(mode_payload(&f.mode), mode_payload(&original_mode()));
        for index in 2..=4 {
            let mut f = Fake::new();
            f.fail_at = Some(index);
            assert!(exercise(&mut f, false).is_err());
            assert_eq!(f.gains, [-4., 0.]);
            assert_eq!(mode_payload(&f.mode), mode_payload(&original_mode()));
            assert!(!f.events.iter().any(|e| e == "Play"));
        }
    }
    #[test]
    fn cancellation_before_changes_and_cleanup_failure_are_explicit() {
        let mut f = Fake::new();
        assert!(exercise(&mut f, true).is_err());
        assert_eq!(f.events, ["ReadMode", "ReadGain"]);
        let mut f = Fake::new();
        f.fail_at = Some(6);
        let error = exercise(&mut f, false).unwrap_err().to_string();
        assert!(error.contains("restoration failed"));
        assert_eq!(
            &f.events[6..],
            ["SetGain", "SetMode", "ReadMode", "ReadGain"]
        );
    }
    #[test]
    fn cancellation_between_setup_steps_skips_remaining_setup_and_restores() {
        for index in 2..=4 {
            let cancel = Arc::new(AtomicBool::new(false));
            let mut f = Fake::new();
            f.cancel_after = Some((index, cancel.clone()));
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(run(&mut f, &example_plan(), &cancel));
            assert!(result.is_err());
            assert!(!f.events.iter().any(|e| e == "Play"));
            if index == 2 {
                assert!(!f.events.iter().any(|e| e == "Prepare"));
                assert_eq!(f.events.iter().filter(|e| *e == "SetGain").count(), 1);
            }
            if index == 3 {
                assert!(!f.events.iter().any(|e| e == "Prepare"));
            }
            assert_eq!(f.gains, [-4., 0.]);
            assert_eq!(mode_payload(&f.mode), mode_payload(&original_mode()));
            assert_eq!(
                &f.events[f.events.len() - 4..],
                ["SetGain", "SetMode", "ReadMode", "ReadGain"]
            );
        }
    }
    #[test]
    fn cancellation_during_ready_skips_dispatch_and_pending_handshake_is_dropped() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let cancel = AtomicBool::new(false);
        let mut dispatched = false;
        let result = rt.block_on(cancellable(
            async {
                // A readiness future can become ready after the user cancelled.
                cancel.store(true, Ordering::Release);
                check_cancel(&cancel)?;
                dispatched = true;
                Ok(())
            },
            &cancel,
            Duration::from_secs(1),
        ));
        assert!(result.is_err());
        assert!(!dispatched);
        cancel.store(false, Ordering::Release);
        let result = rt.block_on(cancellable(
            async {
                cancel.store(true, Ordering::Release);
                std::future::pending::<Result<()>>().await
            },
            &cancel,
            Duration::from_secs(1),
        ));
        assert!(result.is_err());
    }
    #[test]
    fn original_sweep_has_exact_dimensions_peak_bound_and_trailing_silence() {
        let p = example_plan();
        let x = reference(&p).unwrap();
        assert_eq!(x.len(), 264000);
        assert_eq!(x[0], 0.);
        assert!(x.iter().all(|v| v.is_finite() && v.abs() <= 0.177829));
        assert!(x[240000..].iter().all(|v| *v == 0.));
        let ratio = (24000_f64 / 10.).ln();
        let k = (240000. * (23700_f64 / 10.).ln() / ratio).round() as usize;
        assert_eq!(240000 - k, 388);
        assert!(x[239999].abs() < 1e-5);
        let mut bad = p;
        bad.sweep.samples = u32::MAX;
        assert!(reference(&bad).is_err());
    }
}

#[cfg(test)]
mod transport_tests;
