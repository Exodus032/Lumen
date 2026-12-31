//! MIME type and `codecs` parameter parsing.
//!
//! [`can_play`] implements `HTMLMediaElement.canPlayType`; [`is_type_supported`]
//! implements `MediaSource.isTypeSupported` (and `SourceBuffer` checks), which
//! additionally validates the `width`/`height`/`framerate`/`eotf` parameters a
//! page may pass.
//!
//! Supported containers: MP4/fMP4 with H.264/HEVC/AV1/VP9 + AAC/Opus/FLAC/MP3,
//! WebM with VP8/VP9/AV1 + Opus/Vorbis, bare MP3 and AAC (ADTS), and the files
//! without MSE support: Ogg with Vorbis/Opus/FLAC, native FLAC and WAV. Codecs are gated on the decoders
//! actually present at runtime: VP8/VP9 need the "VP9 Video Extensions"
//! decoder MFT, HEVC that of its store package, Opus the built-in one. AV1
//! always decodes.
//!
//! The answers for the audio formats equal Chrome's (checked against 159),
//! except that VP8 in Ogg is not claimed: only the audio of an Ogg file
//! plays.

use std::sync::LazyLock;

use lumen_common::media::{CanPlay, MAX_VIDEO_FRAME};

use crate::audio::mpeg::Format;
use crate::{decode, mp4, segment};

/// Container flavour: which element/track the type is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
}

/// A container family this crate demuxes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Container {
    Mp4,
    Webm,
    Ogg,
    Flac,
    Wav,
    Mp3,
    /// AAC with ADTS headers.
    Adts,
    /// MPEG transport streams: only for Media Source.
    Ts,
    /// Playlists of HTTP Live Streaming: not for Media Source.
    Hls,
}

/// A codec string this crate can decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecName {
    /// `avc1.PPCCLL` (H.264 / AVC), also `avc3` (parameter sets among the
    /// pictures).
    Avc1 {
        profile: u8,
        level: u8,
    },
    /// `hvc1.P.C.TLLL[.constraints]`, also `hev1`.
    Hevc {
        depth: u8,
        level: u8,
    },
    /// `av01.P.LLT.DD[.M.CCC.cp.tc.mc.F]`.
    Av1 {
        profile: u8,
        depth: u8,
        level: u8,
    },
    /// `mp4a.40.<objectType>` (AAC-LC 2, HE-AAC 5, HE-AACv2 29), or
    /// `mp4a.66` and `mp4a.67` (MPEG-2 AAC).
    Aac {
        object_type: u8,
    },
    /// `mp4a.40`: MPEG-4 audio of some type.
    Mpeg4Audio,
    /// `mp3`, `mp4a.69` or `mp4a.6B`.
    Mp3,
    /// `vp8` or `vp09.PP.LL.DD`.
    Vp8,
    Vp9,
    /// `opus`.
    Opus,
    /// `vorbis`.
    Vorbis,
    /// `flac` / `fLaC`.
    Flac,
    /// `1`: the WAVE format tag of linear PCM.
    Pcm,
}

/// Highest H.264 level (`level_idc`) advertised as "probably".
const MAX_PROBABLE_LEVEL: u8 = 42;
/// Highest H.264 level the decoder is asked to handle (level 5.2 = 4K30).
const MAX_SUPPORTED_LEVEL: u8 = 52;

/// The same two for HEVC (30 times the level: 4.1 and 5.2)…
const HEVC_LEVELS: (u8, u8) = (123, 156);
/// …and for AV1 (`seq_level_idx` of 4.1 and 5.2).
const AV1_LEVELS: (u8, u8) = (9, 14);

/// The essence and MIME parameters of a media type string.
struct Parsed {
    essence: String,
    kind: Kind,
    container: Container,
    /// Unquoted `codecs` entries, in order.
    codecs: Vec<String>,
    /// `name=value` parameters (lowercased names, unquoted values).
    params: Vec<(String, String)>,
}

fn parse(mime: &str) -> Option<Parsed> {
    let mut parts = mime.split(';');
    let essence = parts.next()?.trim().to_ascii_lowercase();
    let (kind, container) = match essence.as_str() {
        "video/mp4" => (Kind::Video, Container::Mp4),
        "audio/mp4" | "audio/x-m4a" => (Kind::Audio, Container::Mp4),
        "video/x-m4v" => (Kind::Video, Container::Mp4),
        "audio/mpeg" | "audio/mp3" | "audio/x-mp3" => (Kind::Audio, Container::Mp3),
        "audio/aac" => (Kind::Audio, Container::Adts),
        "video/mp2t" => (Kind::Video, Container::Ts),
        "video/webm" => (Kind::Video, Container::Webm),
        "audio/webm" => (Kind::Audio, Container::Webm),
        "audio/ogg" | "video/ogg" | "application/ogg" => (Kind::Audio, Container::Ogg),
        "audio/flac" => (Kind::Audio, Container::Flac),
        "audio/wav" | "audio/x-wav" => (Kind::Audio, Container::Wav),
        "application/vnd.apple.mpegurl"
        | "application/x-mpegurl"
        | "audio/mpegurl"
        | "audio/x-mpegurl" => (Kind::Video, Container::Hls),
        _ => return None,
    };
    let mut param_map = Vec::new();
    for part in parts {
        let Some((name, value)) = part.split_once('=') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().trim_matches('"').trim();
        if name.is_empty() {
            continue;
        }
        param_map.push((name, value.to_owned()));
    }
    let codecs = param_map
        .iter()
        .filter(|(name, value)| name == "codecs" && !value.is_empty())
        // An empty entry in a list is no codec: nothing matches it.
        .flat_map(|(_, value)| value.split(','))
        .map(|c| c.trim().to_owned())
        .collect();
    Some(Parsed {
        essence,
        kind,
        container,
        codecs,
        params: param_map,
    })
}

/// Classify one `codecs` entry.
pub(crate) fn classify(codec: &str) -> Option<CodecName> {
    // Chrome knows these in exactly these spellings.
    match codec {
        "opus" | "Opus" => return Some(CodecName::Opus),
        "vorbis" => return Some(CodecName::Vorbis),
        "flac" | "fLaC" => return Some(CodecName::Flac),
        "1" => return Some(CodecName::Pcm),
        "mp3" | "mp4a.69" | "mp4a.6B" => return Some(CodecName::Mp3),
        "mp4a.66" => return Some(CodecName::Aac { object_type: 1 }),
        "mp4a.67" => return Some(CodecName::Aac { object_type: 2 }),
        "mp4a.40" => return Some(CodecName::Mpeg4Audio),
        _ => {}
    }
    if let Some(rest) = codec
        .strip_prefix("hvc1.")
        .or_else(|| codec.strip_prefix("hev1."))
    {
        return hevc(rest);
    }
    if let Some(rest) = codec.strip_prefix("av01.") {
        return av1(rest);
    }
    if let Some(rest) = codec
        .strip_prefix("avc1.")
        .or_else(|| codec.strip_prefix("avc3."))
    {
        if rest.len() != 6 || !rest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let profile = u8::from_str_radix(&rest[0..2], 16).ok()?;
        let level = u8::from_str_radix(&rest[4..6], 16).ok()?;
        // Baseline (42), main (4D) and high (64) profiles. High 10/4:4:4 and
        // the constraint-byte variants we cannot decode are rejected.
        if matches!(profile, 0x42 | 0x4D | 0x64) {
            return Some(CodecName::Avc1 { profile, level });
        }
        return None;
    }
    if let Some(rest) = codec.strip_prefix("mp4a.40.") {
        let object_type: u8 = rest.parse().ok()?;
        // AAC-LC, HE-AAC (SBR) and HE-AACv2 (PS).
        if matches!(object_type, 2 | 5 | 29) {
            return Some(CodecName::Aac { object_type });
        }
        return None;
    }
    if codec == "vp8" || codec == "vp8.0" {
        return Some(CodecName::Vp8);
    }
    if codec == "vp9" {
        return Some(CodecName::Vp9);
    }
    if let Some(rest) = codec.strip_prefix("vp09.") {
        // vp09.PP.LL.DD[.CC.CP.TC.MC]: profile, level, bit depth and
        // optional colour fields, all of two digits. (The decoder of Windows
        // has the profiles with 4:2:0.)
        let parts: Vec<&str> = rest.split('.').collect();
        let numbers = parts
            .iter()
            .all(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit()));
        let known = matches!(parts[0], "00" | "02") && matches!(parts.len(), 3 | 7 | 8);
        return (numbers && known).then_some(CodecName::Vp9);
    }
    None
}

/// The part of an HEVC codec string after `hvc1.` (ISO/IEC 14496-15 E.3).
fn hevc(rest: &str) -> Option<CodecName> {
    let mut parts = rest.split('.');
    let profile = parts.next()?;
    let profile = profile.strip_prefix(['A', 'B', 'C']).unwrap_or(profile);
    let depth = match profile.parse::<u8>().ok()? {
        // Main and Main Still Picture; Main 10.
        1 | 3 => 8,
        2 => 10,
        _ => return None,
    };
    u32::from_str_radix(parts.next()?, 16).ok()?;
    let level = parts.next()?.strip_prefix(['L', 'H'])?.parse().ok()?;
    let mut constraints = 0;
    for byte in parts {
        u8::from_str_radix(byte, 16).ok()?;
        constraints += 1;
    }
    (constraints <= 6).then_some(CodecName::Hevc { depth, level })
}

/// The part of an AV1 codec string after `av01.` (AV1 in ISOBMFF, 5).
fn av1(rest: &str) -> Option<CodecName> {
    let parts: Vec<&str> = rest.split('.').collect();
    let number = |part: &str, digits: usize| {
        let plain = part.len() == digits && part.bytes().all(|b| b.is_ascii_digit());
        plain.then(|| part.parse::<u16>().ok()).flatten()
    };
    let &[profile, level, depth, ref colours @ ..] = parts.as_slice() else {
        return None;
    };
    let level = level.strip_suffix(['M', 'H'])?;
    let level = number(level, 2).filter(|&level| level <= 31)? as u8;
    let depth = number(depth, 2).filter(|depth| matches!(depth, 8 | 10 | 12))? as u8;
    let profile = number(profile, 1).filter(|&profile| profile <= 2)? as u8;
    // (Only the last profile has 12 bits.)
    if (depth == 12 && profile < 2) || colours.len() > 6 {
        return None;
    }
    for (part, digits) in colours.iter().zip([1, 3, 2, 2, 2, 1]) {
        number(part, digits)?;
    }
    Some(CodecName::Av1 {
        profile,
        depth,
        level,
    })
}

/// What a video level means here.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Smooth,
    /// Decodes, but maybe not in time.
    High,
    TooHigh,
}

fn level_of(codec: CodecName) -> Level {
    let (level, (smooth, most)) = match codec {
        CodecName::Avc1 { level, .. } => (level, (MAX_PROBABLE_LEVEL, MAX_SUPPORTED_LEVEL)),
        CodecName::Hevc { level, .. } => (level, HEVC_LEVELS),
        CodecName::Av1 { level, .. } => (level, AV1_LEVELS),
        _ => return Level::Smooth,
    };
    if level <= smooth {
        Level::Smooth
    } else if level <= most {
        Level::High
    } else {
        Level::TooHigh
    }
}

/// Whether a classified codec fits a container of `kind`.
fn fits_container(container: Container, kind: Kind, codec: CodecName) -> bool {
    match codec {
        CodecName::Avc1 { .. } => {
            matches!(container, Container::Mp4 | Container::Ts | Container::Hls)
                && kind == Kind::Video
        }
        CodecName::Hevc { .. } => container == Container::Mp4 && kind == Kind::Video,
        CodecName::Av1 { .. } => {
            matches!(container, Container::Mp4 | Container::Webm) && kind == Kind::Video
        }
        CodecName::Aac { .. } => {
            matches!(container, Container::Mp4 | Container::Ts | Container::Hls)
        }
        CodecName::Mpeg4Audio => container == Container::Mp4,
        CodecName::Mp3 => matches!(
            container,
            Container::Mp4 | Container::Mp3 | Container::Ts | Container::Hls
        ),
        CodecName::Vp8 => container == Container::Webm && kind == Kind::Video,
        CodecName::Vp9 => {
            matches!(container, Container::Mp4 | Container::Webm) && kind == Kind::Video
        }
        // An audio codec listed on a `video/webm` type is legal (as one of
        // two entries); only the full list decides.
        CodecName::Opus => matches!(container, Container::Webm | Container::Mp4 | Container::Ogg),
        CodecName::Vorbis => matches!(container, Container::Webm | Container::Ogg),
        CodecName::Flac => matches!(container, Container::Mp4 | Container::Ogg),
        CodecName::Pcm => container == Container::Wav,
    }
}

/// VP8/VP9 decoder availability, probed once per process.
static VPX: LazyLock<bool> = LazyLock::new(decode::vp9_available);
/// Opus decoder availability, probed once per process.
static OPUS: LazyLock<bool> = LazyLock::new(decode::opus_available);

/// Probe the decoders on a thread of their own, so that whoever asks later
/// waits for the rest of it only.
#[cfg(windows)]
pub(crate) fn prepare() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("lumen-codecs".to_owned())
            .spawn(|| {
                let _com = crate::sys::com::ComGuard::new();
                LazyLock::force(&VPX);
                LazyLock::force(&OPUS);
                decode::hevc_available(8);
                decode::av1_in_windows(8);
            });
    });
}

/// Whether the runtime has a decoder for this codec (MP4's H.264/AAC are
/// gated at the engine level by `MediaEngine::media_foundation_available`).
fn available(codec: CodecName) -> bool {
    match codec {
        CodecName::Avc1 { .. }
        | CodecName::Av1 { .. }
        | CodecName::Aac { .. }
        | CodecName::Mpeg4Audio
        | CodecName::Mp3
        | CodecName::Vorbis
        | CodecName::Flac
        | CodecName::Pcm => true,
        CodecName::Vp8 | CodecName::Vp9 => *VPX,
        CodecName::Hevc { depth, .. } => decode::hevc_available(depth),
        CodecName::Opus => *OPUS,
    }
}

/// `HTMLMediaElement.canPlayType` semantics.
pub fn can_play(mime: &str) -> CanPlay {
    let Some(parsed) = parse(mime) else {
        return CanPlay::No;
    };
    if parsed.container == Container::Ts {
        return CanPlay::No;
    }
    if parsed.codecs.is_empty() {
        return match parsed.container {
            // The type names the codec.
            Container::Flac | Container::Mp3 | Container::Adts => CanPlay::Probably,
            // The container is understood but the codec is unknown.
            _ => CanPlay::Maybe,
        };
    }
    // Every listed codec decodes: "probably", unless a video level is
    // beyond what plays smoothly. An audio-only `video/mp4` is "probably"
    // too, as in Chrome.
    let mut best = CanPlay::Probably;
    for codec in &parsed.codecs {
        let Some(classified) = classify(codec) else {
            return CanPlay::No;
        };
        // (The short name is WebM's own.)
        if !fits_container(parsed.container, parsed.kind, classified)
            || (parsed.container == Container::Mp4 && codec == "vp9")
        {
            return CanPlay::No;
        }
        if !available(classified) {
            return CanPlay::No;
        }
        if classified == CodecName::Mpeg4Audio {
            best = CanPlay::Maybe;
        }
        match level_of(classified) {
            Level::Smooth => {}
            // Chrome claims H.264 of any level.
            Level::TooHigh if !matches!(classified, CodecName::Avc1 { .. }) => {
                return CanPlay::No;
            }
            _ => best = CanPlay::Maybe,
        }
    }
    best
}

/// `MediaSource.isTypeSupported` semantics: like [`can_play`] but requiring an
/// explicit, decodable codec list and validating the MSE parameters.
pub fn is_type_supported(mime: &str) -> bool {
    let Some(parsed) = parse(mime) else {
        return false;
    };
    match parsed.essence.as_str() {
        // Their types say it all.
        "audio/mpeg" | "audio/aac" => return parsed.codecs.is_empty(),
        // (Without codecs, too, though no source buffer can be made of it.)
        "video/mp2t" => {}
        "video/mp4" | "audio/mp4" | "video/webm" | "audio/webm" if !parsed.codecs.is_empty() => {}
        _ => return false,
    }
    for codec in &parsed.codecs {
        let Some(classified) = classify(codec) else {
            return false;
        };
        if !fits_container(parsed.container, parsed.kind, classified)
            || (parsed.container == Container::Mp4 && codec == "vp9")
            || parsed.container != Container::Ts
                && matches!(
                    classified,
                    CodecName::Mp3 | CodecName::Mpeg4Audio | CodecName::Aac { object_type: 1 }
                )
        {
            return false;
        }
        if !available(classified) {
            return false;
        }
        // An audio-only container buffer is fine (Twitch).
        if level_of(classified) == Level::TooHigh {
            return false;
        }
    }
    for (name, value) in &parsed.params {
        match name.as_str() {
            "width" => match value.parse::<u32>() {
                Ok(w) if w == 0 || w > MAX_VIDEO_FRAME.0 => return false,
                Ok(_) => {}
                Err(_) => return false,
            },
            "height" => match value.parse::<u32>() {
                Ok(h) if h == 0 || h > MAX_VIDEO_FRAME.1 => return false,
                Ok(_) => {}
                Err(_) => return false,
            },
            "framerate" => match value.parse::<f64>() {
                Ok(f) if f > 0.0 && f <= 60.0 => {}
                _ => return false,
            },
            _ => {}
        }
    }
    true
}

/// Whether nothing in a supported type is decoded in software that costs much:
/// AV1 without a decoder of Windows.
pub fn power_efficient(mime: &str) -> bool {
    let codecs = parse(mime).map(|parsed| parsed.codecs).unwrap_or_default();
    codecs.iter().all(|codec| match classify(codec) {
        Some(CodecName::Av1 { profile, depth, .. }) => {
            profile == 0 && decode::av1_in_windows(depth)
        }
        _ => true,
    })
}

/// The tracks a source buffer of a supported MIME type fills (used by
/// `MediaPlayer::add_source_buffer`): pictures, sound or both.
pub fn source_buffer_kinds(mime: &str) -> Option<Vec<mp4::Kind>> {
    if !is_type_supported(mime) {
        return None;
    }
    let parsed = parse(mime)?;
    let is_video = |codec: &String| {
        matches!(
            classify(codec),
            Some(
                CodecName::Avc1 { .. }
                    | CodecName::Hevc { .. }
                    | CodecName::Av1 { .. }
                    | CodecName::Vp8
                    | CodecName::Vp9
            )
        )
    };
    if parsed.codecs.is_empty() {
        // The types of bare frames say it all; a transport stream's does not.
        return matches!(parsed.container, Container::Mp3 | Container::Adts)
            .then(|| vec![mp4::Kind::Audio]);
    }
    // An audio-only `video/mp4` buffer carries the audio track.
    let video = parsed.codecs.iter().any(is_video);
    let audio = !parsed.codecs.iter().all(is_video);
    let kinds = [(video, mp4::Kind::Video), (audio, mp4::Kind::Audio)];
    Some(kinds.into_iter().filter(|k| k.0).map(|k| k.1).collect())
}

/// The MIME essence (e.g. `"video/mp4"`), lowercased.
pub fn essence(mime: &str) -> Option<String> {
    parse(mime).map(|p| p.essence)
}

/// The parser of a supported source-buffer type.
pub fn container(mime: &str) -> Option<segment::Container> {
    Some(match parse(mime)?.container {
        Container::Ts => {
            let kinds = source_buffer_kinds(mime)?;
            segment::Container::Ts {
                video: kinds.contains(&mp4::Kind::Video),
                audio: kinds.contains(&mp4::Kind::Audio),
            }
        }
        Container::Mp4 => segment::Container::Mp4,
        Container::Webm => segment::Container::Webm,
        Container::Mp3 => segment::Container::Mpeg(Format::Mp3),
        Container::Adts => segment::Container::Mpeg(Format::Adts),
        Container::Ogg | Container::Flac | Container::Wav | Container::Hls => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_containers_are_maybe_but_not_mse_supported() {
        assert_eq!(can_play("video/mp4"), CanPlay::Maybe);
        assert_eq!(can_play("audio/mp4"), CanPlay::Maybe);
        assert_eq!(can_play("video/webm"), CanPlay::Maybe);
        assert_eq!(can_play("audio/webm"), CanPlay::Maybe);
        assert!(!is_type_supported("video/mp4"));
        assert!(!is_type_supported("audio/mp4"));
        assert!(!is_type_supported("video/webm"));
        assert!(!is_type_supported("audio/webm"));
    }

    /// As in Chromium 150.
    #[test]
    fn playlists() {
        for kind in [
            "application/vnd.apple.mpegurl",
            "application/x-mpegURL",
            "audio/mpegurl",
            "audio/x-mpegurl",
        ] {
            assert_eq!(can_play(kind), CanPlay::Maybe, "{kind}");
            assert!(!is_type_supported(kind));
        }
        let with = |codecs| can_play(&format!("application/x-mpegurl; codecs=\"{codecs}\""));
        assert_eq!(with("avc1.42E01E,mp4a.40.2"), CanPlay::Probably);
        for codecs in ["hvc1.1.6.L93.B0", "vp9", "ac-3", "foo"] {
            assert_eq!(with(codecs), CanPlay::No, "{codecs}");
        }
        assert_eq!(can_play("video/mpegurl"), CanPlay::No);
    }

    #[test]
    fn avc1_levels() {
        assert_eq!(
            can_play("video/mp4; codecs=\"avc1.42E01E\""),
            CanPlay::Probably
        );
        assert_eq!(
            can_play("video/mp4; codecs=\"avc1.64001f\""),
            CanPlay::Probably
        );
        assert_eq!(can_play("video/mp4; codecs=avc1.4D401F"), CanPlay::Probably);
        // Level 5.1 is decodable but above the "probably" ceiling.
        assert_eq!(
            can_play("video/mp4; codecs=\"avc1.640033\""),
            CanPlay::Maybe
        );
        assert!(is_type_supported("video/mp4; codecs=\"avc1.640033\""));
        // What the BBC's player asks.
        let inside = "video/mp4;codecs=\"avc3.64001F\";width=\"960\";height=\"540\"";
        assert!(is_type_supported(inside));
        assert_eq!(can_play(inside), CanPlay::Probably);
        assert_eq!(source_buffer_kinds(inside), Some(vec![mp4::Kind::Video]));
        assert!(!is_type_supported("video/mp4; codecs=\"avc1.640035\""));
        // High 10 profile is not decoded.
        assert_eq!(can_play("video/mp4; codecs=\"avc1.6e001e\""), CanPlay::No);
    }

    #[test]
    fn aac_object_types() {
        for codec in ["mp4a.40.2", "mp4a.40.5", "mp4a.40.29"] {
            let mime = format!("audio/mp4; codecs=\"{codec}\"");
            assert_eq!(can_play(&mime), CanPlay::Probably, "{mime}");
            assert!(is_type_supported(&mime), "{mime}");
        }
        assert_eq!(can_play("audio/mp4; codecs=\"mp4a.40.34\""), CanPlay::No);
        assert!(!is_type_supported("audio/mp4; codecs=\"mp4a.40.34\""));
    }

    #[test]
    fn combined_video_audio_codecs() {
        let mime = "video/mp4; codecs=\"avc1.64001f, mp4a.40.2\"";
        assert_eq!(can_play(mime), CanPlay::Probably);
        assert!(is_type_supported(mime));
        // A video codec on an audio container is wrong.
        assert_eq!(can_play("audio/mp4; codecs=\"avc1.42E01E\""), CanPlay::No);
        // An audio-only `video/mp4` plays (Chrome says "probably").
        let audio_only = "video/mp4;codecs=\"mp4a.40.2\"";
        assert_eq!(can_play(audio_only), CanPlay::Probably);
        assert!(is_type_supported(audio_only));
        assert_eq!(
            source_buffer_kinds(audio_only),
            Some(vec![mp4::Kind::Audio])
        );
        assert_eq!(
            source_buffer_kinds(mime),
            Some(vec![mp4::Kind::Video, mp4::Kind::Audio])
        );
    }

    #[test]
    fn unsupported_codecs_and_containers() {
        for mime in [
            // Without its parameters, cut short, or in capitals.
            "video/mp4; codecs=\"hvc1\"",
            "video/mp4; codecs=\"hvc1.1.6\"",
            "video/mp4; codecs=\"HVC1.1.6.L93.B0\"",
            "video/mp4; codecs=\"av01\"",
            "video/mp4; codecs=\"av01.0.05\"",
            "video/mp4; codecs=\"av01.0.5M.08\"",
            "video/mp4; codecs=\"av01.0.05X.08\"",
            // 4:2:2, 12 bits in the wrong profile, level 6.2.
            "video/mp4; codecs=\"hvc1.4.10.L93.B0\"",
            "video/mp4; codecs=\"av01.3.05M.08\"",
            "video/mp4; codecs=\"av01.0.05M.12\"",
            "video/mp4; codecs=\"hvc1.1.6.L186.B0\"",
            "video/mp4; codecs=\"av01.0.18M.08\"",
            // In the wrong container.
            "video/webm; codecs=\"hvc1.1.6.L93.B0\"",
            "audio/mp4; codecs=\"av01.0.05M.08\"",
            "audio/mp4; codecs=\"ec-3\"",
            "video/mp4; codecs=\"vp09.01.10.08\"",
            "video/mp4; codecs=\"vp09.00.10\"",
            "application/octet-stream",
        ] {
            assert_eq!(can_play(mime), CanPlay::No, "{mime}");
            assert!(!is_type_supported(mime), "{mime}");
        }
    }

    #[test]
    fn hevc_and_av1_follow_the_installed_decoders() {
        let hevc = [decode::hevc_available(8), decode::hevc_available(10)];
        for (mime, decodes) in [
            ("video/mp4; codecs=\"hvc1.1.6.L93.B0\"", hevc[0]),
            ("video/mp4; codecs=\"hev1.1.6.H120\"", hevc[0]),
            ("video/mp4; codecs=\"hvc1.A1.6.L93.B0, mp4a.40.2\"", hevc[0]),
            ("video/mp4; codecs=\"hvc1.2.4.L120.B0\"", hevc[1]),
            ("video/mp4; codecs=\"av01.0.05M.08\"", true),
            ("video/webm; codecs=\"av01.0.09M.08\"", true),
            ("video/mp4; codecs=\"av01.1.05M.08\"", true),
            ("video/webm; codecs=\"av01.2.05M.12\"", true),
            ("video/mp4; codecs=\"av01.0.05M.10.0.110.01.01.01.0\"", true),
            // PQ.
            ("video/mp4; codecs=\"av01.0.05M.10.0.110.09.16.09.0\"", true),
        ] {
            let expected = if decodes {
                CanPlay::Probably
            } else {
                CanPlay::No
            };
            assert_eq!(can_play(mime), expected, "{mime}");
            assert_eq!(is_type_supported(mime), decodes, "{mime}");
            let mut kinds = vec![mp4::Kind::Video];
            kinds.extend(mime.contains("mp4a").then_some(mp4::Kind::Audio));
            assert_eq!(
                source_buffer_kinds(mime),
                decodes.then_some(kinds),
                "{mime}"
            );
        }
        let eight = "video/mp4; codecs=\"mp4a.40.2, av01.0.05M.08\"";
        assert_eq!(power_efficient(eight), decode::av1_in_windows(8));
        assert!(!power_efficient("video/mp4; codecs=\"av01.1.05M.08\""));
        assert!(power_efficient("video/mp4; codecs=\"avc1.64001f\""));
    }

    #[test]
    fn hevc_and_av1_strings_are_read() {
        let hevc = |depth, level| Some(CodecName::Hevc { depth, level });
        let av1 = |depth, level| {
            Some(CodecName::Av1 {
                profile: 0,
                depth,
                level,
            })
        };
        assert_eq!(classify("hvc1.1.6.L93.B0"), hevc(8, 93));
        assert_eq!(classify("hev1.2.4.H150"), hevc(10, 150));
        assert_eq!(classify("hvc1.1.6.L93.B0.0.0.0.0.0.0"), None);
        assert_eq!(classify("av01.0.08M.10"), av1(10, 8));
        assert_eq!(classify("av01.0.31H.08.0.110"), av1(8, 31));
        assert_eq!(classify("av01.0.32M.08"), None);
    }

    #[test]
    fn webm_codecs_follow_the_installed_decoders() {
        // The demuxer always understands these containers; the codecs are
        // reported only when their MF decoders exist.
        for (mime, video) in [
            ("video/webm; codecs=\"vp9\"", true),
            ("video/webm; codecs=\"vp8\"", true),
            ("video/webm; codecs=\"vp09.00.10.08\"", true),
            ("audio/webm; codecs=\"opus\"", false),
        ] {
            if video {
                if decode::vp9_available() {
                    assert_eq!(can_play(mime), CanPlay::Probably, "{mime}");
                    assert!(is_type_supported(mime), "{mime}");
                    assert_eq!(source_buffer_kinds(mime), Some(vec![mp4::Kind::Video]));
                } else {
                    assert_eq!(can_play(mime), CanPlay::No, "{mime}");
                    assert!(!is_type_supported(mime), "{mime}");
                }
            } else if decode::opus_available() {
                assert_eq!(can_play(mime), CanPlay::Probably, "{mime}");
                assert!(is_type_supported(mime), "{mime}");
                assert_eq!(source_buffer_kinds(mime), Some(vec![mp4::Kind::Audio]));
            } else {
                assert_eq!(can_play(mime), CanPlay::No, "{mime}");
            }
        }
        let vorbis = "audio/webm; codecs=\"vorbis\"";
        assert_eq!(can_play(vorbis), CanPlay::Probably);
        assert!(is_type_supported(vorbis));
        assert_eq!(source_buffer_kinds(vorbis), Some(vec![mp4::Kind::Audio]));
        // WebM codecs on an MP4 container are invalid.
        assert_eq!(can_play("video/mp4; codecs=\"vp9\""), CanPlay::No);
        if decode::vp9_available() && decode::opus_available() {
            let combined = "video/webm; codecs=\"vp9, opus\"";
            assert_eq!(can_play(combined), CanPlay::Probably);
            assert!(is_type_supported(combined));
            assert_eq!(
                source_buffer_kinds(combined),
                Some(vec![mp4::Kind::Video, mp4::Kind::Audio])
            );
            // Audio-only in a video WebM.
            let audio_only = "video/webm; codecs=\"opus\"";
            assert_eq!(can_play(audio_only), CanPlay::Probably);
            assert!(is_type_supported(audio_only));
            assert_eq!(
                source_buffer_kinds(audio_only),
                Some(vec![mp4::Kind::Audio])
            );
        }
    }

    /// Chrome 159's answers (`canPlayType`, `MediaSource.isTypeSupported`)
    /// for the Ogg, FLAC and WAV types and their codecs in WebM and MP4.
    #[test]
    fn audio_types_answer_like_chrome() {
        use CanPlay::{Maybe, No, Probably};
        if !decode::opus_available() {
            return;
        }
        let codecs = [
            "", "opus", "Opus", "OPUS", "vorbis", "Vorbis", "flac", "fLaC", "FLAC", "1", "theora",
            "speex", "opus,",
        ];
        // Per container: the answer without codecs, then for each of `codecs`
        // ('m' maybe, 'p' probably, '-' no), and whether MSE takes them.
        let table = [
            ("audio/ogg", Maybe, "mpp-p-pp-----", false),
            ("video/ogg", Maybe, "mpp-p-pp-----", false),
            ("application/ogg", Maybe, "mpp-p-pp-----", false),
            ("AUDIO/OGG", Maybe, "mpp-p-pp-----", false),
            ("audio/flac", Probably, "p------------", false),
            ("audio/wav", Maybe, "m--------p---", false),
            ("audio/x-wav", Maybe, "m--------p---", false),
            ("audio/webm", Maybe, "mpp-p--------", true),
            ("video/webm", Maybe, "mpp-p--------", true),
            ("audio/mp4", Maybe, "mpp---pp-----", true),
            ("video/mp4", Maybe, "mpp---pp-----", true),
            ("audio/opus", No, "-------------", false),
            ("audio/vorbis", No, "-------------", false),
            ("audio/x-flac", No, "-------------", false),
            ("audio/wave", No, "-------------", false),
            ("audio/vnd.wave", No, "-------------", false),
        ];
        for (container, bare, answers, mse) in table {
            assert_eq!(can_play(container), bare, "{container}");
            assert!(!is_type_supported(container), "{container}");
            for (codec, answer) in codecs.iter().zip(answers.chars()) {
                let mime = format!("{container}; codecs=\"{codec}\"");
                let expected = match answer {
                    'm' => Maybe,
                    'p' => Probably,
                    _ => No,
                };
                assert_eq!(can_play(&mime), expected, "{mime}");
                let listed = !codec.is_empty() && expected == Probably;
                assert_eq!(is_type_supported(&mime), mse && listed, "{mime}");
            }
        }
        for (mime, expected) in [
            ("audio/ogg; codecs=\"opus, vorbis\"", Probably),
            ("audio/ogg; codecs=\"theora, vorbis\"", No),
            ("audio/ogg;codecs=opus", Probably),
            ("audio/ogg;  codecs = opus", Probably),
            ("audio/ogg; CODECS=opus; rate=48000", Probably),
            ("audio/ogg; codecs='opus'", No),
            ("audio/ogg; foo=bar", Maybe),
            ("audio/wav; codecs=1", Probably),
        ] {
            assert_eq!(can_play(mime), expected, "{mime}");
        }
    }

    #[test]
    fn mse_parameters() {
        let base = "video/mp4; codecs=\"avc1.64001f\"";
        assert!(is_type_supported(&format!(
            "{base}; width=1920; height=1080"
        )));
        assert!(!is_type_supported(&format!(
            "{base}; width=3840; height=2160"
        )));
        assert!(!is_type_supported(&format!("{base}; framerate=120")));
        assert!(is_type_supported(&format!("{base}; framerate=59.94")));
        assert!(is_type_supported(&format!("{base}; eotf=smpte2084")));
        assert!(is_type_supported(&format!("{base}; eotf=arib-std-b67")));
        assert!(is_type_supported(&format!("{base}; eotf=bt709")));
        assert!(!is_type_supported(&format!("{base}; width=abc")));
    }

    /// Chrome 159's answers for transport streams.
    #[test]
    fn transport_streams_answer_like_chrome() {
        for (codecs, source) in [
            ("avc1.42E01E", true),
            ("avc3.64001F", true),
            ("mp4a.40.2", true),
            ("mp4a.40.5", true),
            ("mp4a.66", true),
            ("mp4a.67", true),
            ("mp4a.69", true),
            ("mp4a.6B", true),
            ("mp3", true),
            ("avc1.42E01E,mp4a.40.2", true),
            ("hvc1.1.6.L93.B0", false),
            ("ac-3", false),
            ("opus", false),
            ("flac", false),
            ("vp09.00.10.08", false),
            ("av01.0.05M.08", false),
        ] {
            let mime = format!("video/mp2t; codecs=\"{codecs}\"");
            assert_eq!(is_type_supported(&mime), source, "{mime}");
            assert_eq!(can_play(&mime), CanPlay::No, "{mime}");
            assert!(!is_type_supported(&mime.replace("video", "audio")));
        }
        assert!(is_type_supported("video/mp2t"));
        assert!(container("video/mp2t").is_none());
    }

    #[test]
    fn essences() {
        assert_eq!(
            essence("Video/WebM; codecs=vp9").as_deref(),
            Some("video/webm")
        );
    }

    /// Chrome 159's answers for MP3, AAC and VP9 in MP4.
    #[test]
    fn mpeg_types_answer_like_chrome() {
        use CanPlay::{Maybe, No, Probably};
        for (mime, plays, source) in [
            ("audio/mpeg", Probably, true),
            ("audio/mp3", Probably, false),
            ("audio/x-mp3", Probably, false),
            ("audio/mpeg3", No, false),
            ("audio/aac", Probably, true),
            ("audio/aacp", No, false),
            ("audio/x-m4a", Maybe, false),
            ("audio/x-m4a; codecs=\"mp4a.40.2\"", Probably, false),
            ("video/x-m4v", Maybe, false),
            ("video/x-m4v; codecs=\"avc1.42E01E\"", Probably, false),
            ("audio/mpeg; codecs=\"\"", Probably, true),
            ("audio/mpeg; codecs=\"mp3\"", Probably, false),
            ("audio/mpeg; codecs=\"mp4a.69\"", Probably, false),
            ("audio/mpeg; codecs=\"mp4a.6B\"", Probably, false),
            ("audio/mpeg; codecs=\"mp4a.40.2\"", No, false),
            ("audio/mpeg; codecs=\"mp4a.40.34\"", No, false),
            ("audio/aac; codecs=\"mp4a.40.2\"", No, false),
            ("audio/aac; codecs=\"mp3\"", No, false),
            ("audio/mp4; codecs=\"mp3\"", Probably, false),
            ("audio/mp4; codecs=\"mp4a.69\"", Probably, false),
            ("audio/mp4; codecs=\"mp4a.6B\"", Probably, false),
            ("audio/mp4; codecs=\"mp4a.6b\"", No, false),
            ("audio/mp4; codecs=\"mp4a.67\"", Probably, true),
            ("audio/mp4; codecs=\"mp4a.66\"", Probably, false),
            ("audio/mp4; codecs=\"mp4a.40\"", Maybe, false),
            ("audio/mp4; codecs=\"mp4a\"", No, false),
            ("video/mp4; codecs=\"mp4a.69\"", Probably, false),
            ("video/mp4; codecs=\"vp9\"", No, false),
            ("video/mp4; codecs=\"vp8\"", No, false),
        ] {
            assert_eq!(can_play(mime), plays, "{mime}");
            assert_eq!(is_type_supported(mime), source, "{mime}");
        }
        for mime in [
            "video/mp4; codecs=\"vp09.00.10.08\"",
            "video/mp4; codecs=\"vp09.02.10.10\"",
            "video/mp4; codecs=\"vp09.00.10.08, mp4a.40.2\"",
        ] {
            let decodes = decode::vp9_available();
            let expected = if decodes { Probably } else { No };
            assert_eq!(can_play(mime), expected, "{mime}");
            assert_eq!(is_type_supported(mime), decodes, "{mime}");
        }
    }
}
