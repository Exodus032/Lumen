//! Encoders of Media Foundation: H.264 (`mfh264enc.dll`, software) and
//! AAC-LC. Both are synchronous transforms used on one thread.

use std::mem::ManuallyDrop;

use lumen_common::Error;
use windows::Win32::Media::MediaFoundation::{
    AACMFTEncoder, CMSH264EncoderMFT, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFMediaType,
    IMFSample, IMFTransform, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_USER_DATA,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MFAudioFormat_AAC, MFAudioFormat_PCM,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Audio, MFMediaType_Video,
    MFNominalRange_16_235, MFSampleExtension_CleanPoint, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709, eAVEncCommonRateControlMode_CBR,
    eAVEncCommonRateControlMode_PeakConstrainedVBR,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

use super::com::ComGuard;

fn wrap(what: &'static str) -> impl Fn(windows::core::Error) -> Error {
    move |e| Error::Other(format!("{what}: {e}"))
}

/// Output of an encoder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    /// The input's timestamp.
    pub timestamp_us: i64,
    pub key: bool,
}

/// The parts both encoders share.
struct Transform {
    transform: IMFTransform,
    /// The transform allocates its output samples.
    provides: bool,
    output_size: u32,
}

impl Transform {
    fn start(transform: IMFTransform) -> windows::core::Result<Transform> {
        // SAFETY: a configured transform; messages without pointers.
        let info = unsafe {
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            transform.GetOutputStreamInfo(0)?
        };
        Ok(Transform {
            transform,
            provides: info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0,
            output_size: info.cbSize,
        })
    }

    /// Feed one input; what comes out goes to `out`.
    fn push(
        &self,
        data: &[u8],
        timestamp_us: i64,
        duration_us: i64,
        out: &mut Vec<Packet>,
    ) -> windows::core::Result<()> {
        let sample = make_sample(data, timestamp_us, duration_us)?;
        loop {
            // SAFETY: valid sample, used on this thread only.
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    if !self.pull(out)? {
                        return Err(e);
                    }
                }
                other => {
                    other?;
                    break;
                }
            }
        }
        while self.pull(out)? {}
        Ok(())
    }

    fn drain(&self, out: &mut Vec<Packet>) -> windows::core::Result<()> {
        // SAFETY: messages without pointers.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
        }
        while self.pull(out)? {}
        Ok(())
    }

    /// One output; false: it needs more input.
    fn pull(&self, out: &mut Vec<Packet>) -> windows::core::Result<bool> {
        let ours = if self.provides {
            None
        } else {
            // SAFETY: fresh buffer and sample.
            unsafe {
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(self.output_size.max(4096))?)?;
                Some(sample)
            }
        };
        let mut outputs = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(ours),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0;
        // SAFETY: one output buffer for stream 0; its fields are taken back
        // exactly once.
        let (result, sample) = unsafe {
            let result = self.transform.ProcessOutput(0, &mut outputs, &mut status);
            drop(ManuallyDrop::take(&mut outputs[0].pEvents));
            (result, ManuallyDrop::take(&mut outputs[0].pSample))
        };
        match result {
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
            other => other?,
        }
        if let Some(sample) = sample {
            out.push(read_sample(&sample)?);
        }
        Ok(true)
    }
}

fn read_sample(sample: &IMFSample) -> windows::core::Result<Packet> {
    // SAFETY: valid sample; the slice lives only inside the lock.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
        buffer.Lock(&mut ptr, None, Some(&mut len))?;
        let data = if ptr.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(ptr, len as usize).to_vec()
        };
        buffer.Unlock()?;
        Ok(Packet {
            data,
            timestamp_us: sample.GetSampleTime().unwrap_or(0) / 10,
            key: sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0,
        })
    }
}

fn make_sample(
    data: &[u8],
    timestamp_us: i64,
    duration_us: i64,
) -> windows::core::Result<IMFSample> {
    // SAFETY: the buffer holds `data.len()` bytes; lock and unlock pair up.
    unsafe {
        let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
        let mut ptr = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None)?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(data.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(timestamp_us * 10)?;
        sample.SetSampleDuration(duration_us * 10)?;
        Ok(sample)
    }
}

/// Settings of an [`H264Encoder`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct H264Config {
    /// Even, 48×48 to 4096×2304.
    pub width: u32,
    pub height: u32,
    /// Expected frames per second (bit rate control).
    pub rate: f64,
    pub bitrate: u32,
    /// Frames between key frames.
    pub gop: u32,
    /// The input's matrix (else BT.601).
    pub bt709: bool,
    /// `profile_idc`: 66 (baseline), 77 (main) or 100 (high).
    pub profile: u8,
    /// For a call, or when script asks: an even bit rate instead of an even quality.
    pub live: bool,
}

/// H.264 without frame reordering: each input gives its
/// output at once. Input is tightly packed NV12, output Annex B with SPS and
/// PPS in front of key frames.
pub struct H264Encoder {
    inner: Transform,
    codec: Option<ICodecAPI>,
    duration_us: i64,
    size: usize,
    _com: ComGuard,
}

impl H264Encoder {
    pub fn new(config: H264Config) -> Result<H264Encoder, Error> {
        super::mf_startup().map_err(wrap("Media Foundation"))?;
        let com = ComGuard::new();
        let H264Config { width, height, .. } = config;
        // SAFETY: COM factory call with a static CLSID.
        let transform: IMFTransform =
            unsafe { CoCreateInstance(&CMSH264EncoderMFT, None, CLSCTX_INPROC_SERVER) }
                .map_err(wrap("H.264 encoder"))?;
        let codec = transform.cast::<ICodecAPI>().ok();
        set(&codec, &CODECAPI_AVLowLatencyMode, VARIANT::from(true));
        set(
            &codec,
            &CODECAPI_AVEncCommonRateControlMode,
            VARIANT::from(if config.live {
                eAVEncCommonRateControlMode_CBR.0 as u32
            } else {
                eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32
            }),
        );
        set(
            &codec,
            &CODECAPI_AVEncMPVGOPSize,
            VARIANT::from(config.gop.max(1)),
        );
        let configure = || -> windows::core::Result<()> {
            let output = video_type(&MFVideoFormat_H264, &config)?;
            // SAFETY: attribute writes; the encoder wants its output type
            // first.
            unsafe {
                output.SetUINT32(&MF_MT_AVG_BITRATE, config.bitrate.max(10_000))?;
                output.SetUINT32(&MF_MT_MPEG2_PROFILE, config.profile.into())?;
                transform.SetOutputType(0, &output, 0)?;
                transform.SetInputType(0, &video_type(&MFVideoFormat_NV12, &config)?, 0)
            }
        };
        configure().map_err(wrap("H.264 encoder type"))?;
        Ok(H264Encoder {
            inner: Transform::start(transform).map_err(wrap("H.264 encoder start"))?,
            codec,
            duration_us: (1e6 / config.rate.max(1.0)) as i64,
            size: width as usize * height as usize * 3 / 2,
            _com: com,
        })
    }

    /// Encode one frame; `key`: as a key frame.
    pub fn encode(
        &mut self,
        nv12: &[u8],
        timestamp_us: i64,
        key: bool,
        out: &mut Vec<Packet>,
    ) -> Result<(), Error> {
        if nv12.len() != self.size {
            return Err(Error::Other("H.264 encoder: wrong picture size".to_owned()));
        }
        if key {
            set(
                &self.codec,
                &CODECAPI_AVEncVideoForceKeyFrame,
                VARIANT::from(1u32),
            );
        }
        self.inner
            .push(nv12, timestamp_us, self.duration_us, out)
            .map_err(wrap("H.264 encoder"))
    }

    /// Change the target bit rate from the next frame on.
    pub fn set_bitrate(&mut self, bitrate: u32) {
        set(
            &self.codec,
            &CODECAPI_AVEncCommonMeanBitRate,
            VARIANT::from(bitrate.max(10_000)),
        );
    }

    /// Get the frames still inside.
    pub fn finish(&mut self, out: &mut Vec<Packet>) -> Result<(), Error> {
        self.inner.drain(out).map_err(wrap("H.264 encoder"))
    }
}

fn set(codec: &Option<ICodecAPI>, key: &GUID, value: VARIANT) {
    if let Some(codec) = codec {
        // SAFETY: valid interface and VARIANT. (An encoder without the
        // setting keeps its default.)
        let _ = unsafe { codec.SetValue(key, &value) };
    }
}

fn video_type(subtype: &GUID, config: &H264Config) -> windows::core::Result<IMFMediaType> {
    let pair = |a: u32, b: u32| u64::from(a) << 32 | u64::from(b);
    let matrix = if config.bt709 {
        MFVideoTransferMatrix_BT709
    } else {
        MFVideoTransferMatrix_BT601
    };
    // SAFETY: attribute writes on a fresh media type.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(config.width, config.height))?;
        t.SetUINT64(
            &MF_MT_FRAME_RATE,
            pair((config.rate.clamp(1.0, 120.0) * 1000.0) as u32, 1000),
        )?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, matrix.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(t)
    }
}

/// The bit rates (bits per second) the AAC encoder has.
const AAC_RATES: [u32; 4] = [96_000, 128_000, 160_000, 192_000];

/// AAC-LC, raw frames of 1024 samples.
pub struct AacEncoder {
    inner: Transform,
    /// AudioSpecificConfig.
    pub config: Vec<u8>,
    channels: u16,
    rate: u32,
    pcm: Vec<u8>,
    _com: ComGuard,
}

impl AacEncoder {
    pub const RATE: u32 = 48_000;
    pub const FRAME: usize = 1024;

    /// What it can be set to, in bits per second.
    pub const BITRATES: [u32; 4] = AAC_RATES;

    /// The offered bit rate nearest to `wanted`.
    pub fn bitrate(wanted: u32) -> u32 {
        let near = |r: &&u32| r.abs_diff(wanted);
        AAC_RATES
            .iter()
            .min_by_key(near)
            .copied()
            .unwrap_or(128_000)
    }

    /// `rate`: 44,100 or 48,000 Hz.
    pub fn new(rate: u32, channels: u16, bitrate: u32) -> Result<AacEncoder, Error> {
        super::mf_startup().map_err(wrap("Media Foundation"))?;
        let com = ComGuard::new();
        // SAFETY: COM factory call with a static CLSID.
        let transform: IMFTransform =
            unsafe { CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER) }
                .map_err(wrap("AAC encoder"))?;
        let count = u32::from(channels);
        let audio_type = |subtype: &GUID| -> windows::core::Result<IMFMediaType> {
            // SAFETY: attribute writes on a fresh media type.
            unsafe {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, count)?;
                Ok(t)
            }
        };
        let configure = || -> windows::core::Result<Vec<u8>> {
            // SAFETY: attribute access on valid media types.
            unsafe {
                let input = audio_type(&MFAudioFormat_PCM)?;
                input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, count * 2)?;
                input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * count * 2)?;
                transform.SetInputType(0, &input, 0)?;
                let output = audio_type(&MFAudioFormat_AAC)?;
                let bytes = Self::bitrate(bitrate) / 8;
                output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
                output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                transform.SetOutputType(0, &output, 0)?;
                // HEAACWAVEINFO's tail (12 bytes), then the config.
                let current = transform.GetOutputCurrentType(0)?;
                let size = current.GetBlobSize(&MF_MT_USER_DATA)?;
                let mut data = vec![0; size as usize];
                current.GetBlob(&MF_MT_USER_DATA, &mut data, None)?;
                Ok(data.split_off(12.min(data.len())))
            }
        };
        let config = configure().map_err(wrap("AAC encoder type"))?;
        Ok(AacEncoder {
            inner: Transform::start(transform).map_err(wrap("AAC encoder start"))?,
            config,
            channels,
            rate,
            pcm: Vec::new(),
            _com: com,
        })
    }

    /// Encode interleaved samples (any number).
    pub fn encode(
        &mut self,
        samples: &[f32],
        timestamp_us: i64,
        out: &mut Vec<Packet>,
    ) -> Result<(), Error> {
        if samples.is_empty() {
            return Ok(());
        }
        self.pcm.clear();
        self.pcm.extend(
            samples
                .iter()
                .flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()),
        );
        let frames = samples.len() / usize::from(self.channels);
        let duration = frames as i64 * 1_000_000 / i64::from(self.rate);
        self.inner
            .push(&self.pcm, timestamp_us, duration, out)
            .map_err(wrap("AAC encoder"))
    }

    pub fn finish(&mut self, out: &mut Vec<Packet>) -> Result<(), Error> {
        self.inner.drain(out).map_err(wrap("AAC encoder"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::{AacDecoder, H264Decoder};
    use lumen_common::tracks::{PixelFormat, VideoFrame};

    fn nals(annexb: &[u8]) -> Vec<Vec<u8>> {
        crate::recorder::h264::nals(annexb)
            .map(<[u8]>::to_vec)
            .collect()
    }

    #[test]
    fn h264_round_trip_keeps_color_time_and_key_frames() {
        let (width, height) = (320, 240);
        let mut encoder = H264Encoder::new(H264Config {
            width,
            height,
            rate: 30.0,
            bitrate: 1_000_000,
            gop: 300,
            bt709: false,
            profile: 66,
            live: false,
        })
        .expect("encoder");
        let mut frame = VideoFrame::black(width, height, PixelFormat::Nv12, 0);
        let mut packets = Vec::new();
        for i in 0..12u8 {
            frame.data[..(width * height) as usize].fill(40 + i * 10);
            let before = packets.len();
            encoder
                .encode(&frame.data, i64::from(i) * 33_333, i == 7, &mut packets)
                .expect("encode");
            assert_eq!(packets.len(), before + 1, "no delay");
        }
        encoder.finish(&mut packets).expect("finish");
        let keys: Vec<usize> = (0..packets.len()).filter(|&i| packets[i].key).collect();
        assert_eq!(keys, [0, 7]);
        let first = nals(&packets[0].data);
        let of = |kind: u8| -> Vec<Vec<u8>> {
            let mut found = first.clone();
            found.retain(|n| n[0] & 31 == kind);
            found
        };
        let mut decoder = H264Decoder::new(&of(7), &of(8), 4, None).expect("decoder");
        let mut lumas = Vec::new();
        let mut take = |decoder: &mut H264Decoder| {
            while let Some(f) = decoder.pull().expect("decode") {
                lumas.push((f.data[f.stride * 100 + 100], (f.pts * 1e6).round() as i64));
            }
        };
        for p in &packets {
            let mut sample = Vec::new();
            for nal in nals(&p.data) {
                sample.extend((nal.len() as u32).to_be_bytes());
                sample.extend(nal);
            }
            decoder
                .push(&sample, p.timestamp_us as f64 / 1e6, 0.033, p.key)
                .expect("push");
            take(&mut decoder);
        }
        decoder.signal_eos().expect("eos");
        take(&mut decoder);
        assert_eq!(lumas.len(), 12);
        for (i, (luma, at)) in lumas.into_iter().enumerate() {
            assert!(
                (i32::from(luma) - (40 + i as i32 * 10)).abs() <= 4,
                "{i}: {luma}"
            );
            // (The decoder rounds to its own frame times.)
            assert!((at - i as i64 * 33_333).abs() <= 1000, "{i}: {at}");
        }
    }

    #[test]
    fn aac_round_trip_keeps_the_tone() {
        assert_eq!(AacEncoder::bitrate(64_000), 96_000);
        assert_eq!(AacEncoder::bitrate(150_000), 160_000);
        let mut encoder = AacEncoder::new(48_000, 2, 128_000).expect("encoder");
        let tone = |i: usize| (i as f32 * 1000.0 / 48_000.0 * std::f32::consts::TAU).sin() * 0.5;
        let samples: Vec<f32> = (0..48_000).flat_map(|i| [tone(i), 0.0]).collect();
        let mut packets = Vec::new();
        for (i, block) in samples.chunks(960).enumerate() {
            encoder
                .encode(block, i as i64 * 10_000, &mut packets)
                .expect("encode");
        }
        encoder.finish(&mut packets).expect("finish");
        assert!((46..=50).contains(&packets.len()), "{}", packets.len());
        let mut decoder = AacDecoder::new(&encoder.config, 48_000, 2).expect("decoder");
        let mut pcm = Vec::new();
        for p in &packets {
            decoder.push(&p.data, 0.0).expect("push");
            while let Some(more) = decoder.pull().expect("decode") {
                pcm.extend(more);
            }
        }
        let middle = &pcm[40_000..60_000];
        let peak = |c: usize| {
            let one = middle.iter().skip(c).step_by(2);
            one.fold(0.0f32, |m, s| m.max(s.abs()))
        };
        assert!((0.45..0.55).contains(&peak(0)), "{}", peak(0));
        assert!(peak(1) < 0.01, "{}", peak(1));
    }
}
