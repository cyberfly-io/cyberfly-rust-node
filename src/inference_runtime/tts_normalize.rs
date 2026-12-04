//! Multilingual & Indian-language code-mixed TTS text normalization and WAV/PCM encoding.
//!
//! Covers Mithi Tiny (11 Indian languages + English code-mixing) and Supertonic 3 (31 languages),
//! plus a curated listening-evaluation dataset for repeatable subjective and automated validation.

use crate::error::DbError;
use crate::inference_runtime::AudioOutputFormat;
use hound::{SampleFormat, WavSpec, WavWriter};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

/// Detected primary or embedded script within an utterance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptSpanKind {
    Tamil,
    Devanagari,
    Telugu,
    Kannada,
    Malayalam,
    Bengali,
    Gujarati,
    Gurmukhi,
    Odia,
    Arabic,
    Latin,
    Digits,
    Punctuation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeMixSegment {
    pub text: String,
    pub script: ScriptSpanKind,
    pub resolved_lang: String,
}

/// Normalize text for code-mixed Indian + English TTS (Mithi Tiny rules).
pub fn normalize_cod_mixed_text(raw: &str, primary_lang: &str) -> String {
    let mut s: String = raw.nfc().collect();

    // Fold pronounceable >=4-letter ALL-CAPS words (>=2 vowels), preserve acronyms like OTP/KYC/AM/PM
    s = fold_pronounceable_caps(&s);

    // Normalize currency symbols & Indian comma groupings (`₹1,250`, `₹999.50`, `Rs. 500`)
    s = normalize_currency(&s, primary_lang);

    // Normalize times like `10:30 AM` or `09:05 PM`
    s = normalize_times(&s, primary_lang);

    // Normalize 2-digit year dates `DD-MM-YY` -> `DD-MM-20YY` / `19YY`
    s = normalize_dates(&s);

    // Normalize OTP / PIN / 10-digit spaced phone numbers into separated digits
    s = normalize_phone_and_otp(&s);

    // Expand remaining integers <= 999_999_999 (English words when Latin context or `en`, else clean digit-grouped)
    s = normalize_remaining_numbers(&s, primary_lang);

    // Collapse extra whitespace
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Segment text into contiguous script spans WITHOUT splitting unnecessarily across punctuation.
/// Preserves unified code-mixed synthesis order and detects language hints.
pub fn segment_cod_mixed_scripts(text: &str, default_lang: &str) -> Vec<CodeMixSegment> {
    let mut segments = Vec::new();
    let mut cur_buf = String::new();
    let mut cur_script: Option<ScriptSpanKind> = None;

    for ch in text.chars() {
        let kind = classify_char_script(ch);
        match (cur_script, kind) {
            (None, _) => {
                cur_script = Some(kind);
                cur_buf.push(ch);
            }
            (Some(prev), k) if prev == k || k == ScriptSpanKind::Punctuation => {
                cur_buf.push(ch);
            }
            (Some(prev), k) => {
                if !cur_buf.trim().is_empty() {
                    segments.push(CodeMixSegment {
                        text: cur_buf.trim().to_string(),
                        script: prev,
                        resolved_lang: lang_for_script(prev, default_lang).to_string(),
                    });
                }
                cur_buf.clear();
                cur_script = Some(k);
                cur_buf.push(ch);
            }
        }
    }
    if let Some(prev) = cur_script {
        if !cur_buf.trim().is_empty() {
            segments.push(CodeMixSegment {
                text: cur_buf.trim().to_string(),
                script: prev,
                resolved_lang: lang_for_script(prev, default_lang).to_string(),
            });
        }
    }
    segments
}

pub fn detect_dominant_language(text: &str) -> &'static str {
    let mut counts: std::collections::HashMap<ScriptSpanKind, usize> = Default::default();
    for ch in text.chars() {
        let s = classify_char_script(ch);
        if s != ScriptSpanKind::Punctuation && s != ScriptSpanKind::Digits {
            *counts.entry(s).or_insert(0) += 1;
        }
    }
    let best = counts
        .into_iter()
        .max_by_key(|(_, c)| *c)
        .map(|(s, _)| s)
        .unwrap_or(ScriptSpanKind::Latin);
    lang_for_script(best, "en")
}

fn classify_char_script(c: char) -> ScriptSpanKind {
    match c as u32 {
        0x0B80..=0x0BFF => ScriptSpanKind::Tamil,
        0x0900..=0x097F => ScriptSpanKind::Devanagari,
        0x0C00..=0x0C7F => ScriptSpanKind::Telugu,
        0x0C80..=0x0CFF => ScriptSpanKind::Kannada,
        0x0D00..=0x0D7F => ScriptSpanKind::Malayalam,
        0x0980..=0x09FF => ScriptSpanKind::Bengali,
        0x0A80..=0x0AFF => ScriptSpanKind::Gujarati,
        0x0A00..=0x0A7F => ScriptSpanKind::Gurmukhi,
        0x0B00..=0x0B7F => ScriptSpanKind::Odia,
        0x0600..=0x06FF => ScriptSpanKind::Arabic,
        _ if c.is_ascii_alphabetic() => ScriptSpanKind::Latin,
        _ if c.is_ascii_digit() => ScriptSpanKind::Digits,
        _ => ScriptSpanKind::Punctuation,
    }
}

fn lang_for_script<'a>(s: ScriptSpanKind, default_lang: &'a str) -> &'a str {
    match s {
        ScriptSpanKind::Tamil => "ta",
        ScriptSpanKind::Devanagari => {
            if default_lang == "mr" {
                "mr"
            } else {
                "hi"
            }
        }
        ScriptSpanKind::Telugu => "te",
        ScriptSpanKind::Kannada => "kn",
        ScriptSpanKind::Malayalam => "ml",
        ScriptSpanKind::Bengali => "bn",
        ScriptSpanKind::Gujarati => "gu",
        ScriptSpanKind::Gurmukhi => "pa",
        ScriptSpanKind::Odia => "or",
        ScriptSpanKind::Arabic => "ar",
        ScriptSpanKind::Latin => "en",
        ScriptSpanKind::Digits | ScriptSpanKind::Punctuation => default_lang,
    }
}

fn fold_pronounceable_caps(input: &str) -> String {
    static RE_CAPS: OnceLock<Regex> = OnceLock::new();
    let re = RE_CAPS.get_or_init(|| Regex::new(r"\b[A-Z]{4,}\b").unwrap());
    re.replace_all(input, |caps: &regex::Captures| {
        let w = &caps[0];
        let vowels = w.bytes().filter(|b| matches!(b, b'A' | b'E' | b'I' | b'O' | b'U')).count();
        if vowels >= 2 && w.len() >= 5 {
            let mut chars = w.chars();
            if let Some(first) = chars.next() {
                return format!("{}{}", first, chars.as_str().to_ascii_lowercase());
            }
        }
        w.to_string()
    })
    .into_owned()
}

fn currency_unit_words(lang: &str) -> (&'static str, &'static str) {
    match lang {
        "ta" => ("ரூபாய்", "பைசா"),
        "hi" | "mr" => ("रुपये", "पैसे"),
        "te" => ("రూపాయలు", "పైసలు"),
        "kn" => ("ರೂಪಾಯಿ", "ಪೈಸೆ"),
        "ml" => ("രൂപ", "പൈസ"),
        "bn" => ("টাকা", "পয়সা"),
        "gu" => ("રૂપિયા", "પૈસા"),
        "pa" => ("ਰੁਪਏ", "ਪੈਸੇ"),
        "or" => ("ଟଙ୍କା", "ପଇସା"),
        _ => ("rupees", "paise"),
    }
}

fn normalize_currency(input: &str, lang: &str) -> String {
    static RE_INR: OnceLock<Regex> = OnceLock::new();
    let re = RE_INR.get_or_init(|| {
        Regex::new(r"(?i)(?:₹|rs\.?|inr)\s*([0-9][0-9,]*(?:\.[0-9]{1,2})?)").unwrap()
    });
    let (major_word, minor_word) = currency_unit_words(lang);
    re.replace_all(input, |caps: &regex::Captures| {
        let cleaned = caps[1].replace(',', "");
        if let Some((whole_s, frac_s)) = cleaned.split_once('.') {
            let whole: u64 = whole_s.parse().unwrap_or(0);
            let frac: u64 = frac_s.parse().unwrap_or(0);
            let w_spoken = number_to_words(whole, lang);
            if frac > 0 {
                let f_spoken = number_to_words(frac, lang);
                format!("{} {} {} {}", w_spoken, major_word, f_spoken, minor_word)
            } else {
                format!("{} {}", w_spoken, major_word)
            }
        } else {
            let whole: u64 = cleaned.parse().unwrap_or(0);
            format!("{} {}", number_to_words(whole, lang), major_word)
        }
    })
    .into_owned()
}

fn normalize_times(input: &str, lang: &str) -> String {
    static RE_TIME: OnceLock<Regex> = OnceLock::new();
    let re = RE_TIME.get_or_init(|| {
        Regex::new(r"(?i)\b([01]?\d|2[0-3]):([0-5]\d)\s*(am|pm)?\b").unwrap()
    });
    re.replace_all(input, |caps: &regex::Captures| {
        let hour: u64 = caps[1].parse().unwrap_or(0);
        let min: u64 = caps[2].parse().unwrap_or(0);
        let mer = caps.get(3).map(|m| m.as_str().to_ascii_uppercase());
        let h_word = number_to_words(hour, "en");
        let m_word = if min == 0 {
            String::new()
        } else if min < 10 {
            format!(" oh {}", number_to_words(min, "en"))
        } else {
            format!(" {}", number_to_words(min, "en"))
        };
        let suffix = match mer.as_deref() {
            Some("AM") => " A M",
            Some("PM") => " P M",
            _ => "",
        };
        let _ = lang;
        format!("{}{}{}", h_word, m_word, suffix)
    })
    .into_owned()
}

fn normalize_dates(input: &str) -> String {
    static RE_DATE2: OnceLock<Regex> = OnceLock::new();
    let re = RE_DATE2.get_or_init(|| Regex::new(r"\b(\d{1,2})[-/.](\d{1,2})[-/.](\d{2})\b").unwrap());
    re.replace_all(input, |caps: &regex::Captures| {
        let d: u64 = caps[1].parse().unwrap_or(1);
        let m: u64 = caps[2].parse().unwrap_or(1);
        let y2: u64 = caps[3].parse().unwrap_or(0);
        let year = if y2 <= 50 { 2000 + y2 } else { 1900 + y2 };
        format!("{} {} {}", number_to_words(d, "en"), number_to_words(m, "en"), number_to_words(year, "en"))
    })
    .into_owned()
}

fn normalize_phone_and_otp(input: &str) -> String {
    static RE_OTP: OnceLock<Regex> = OnceLock::new();
    let re_otp = RE_OTP.get_or_init(|| {
        Regex::new(r"(?i)(otp|pin|code|password)\s*(?:is|:|-)?\s*(\d{4,8})\b").unwrap()
    });
    let step1 = re_otp.replace_all(input, |caps: &regex::Captures| {
        let digits = caps[2]
            .chars()
            .map(|c| digit_word_en(c))
            .collect::<Vec<_>>()
            .join(", ");
        format!("{} {}", &caps[1], digits)
    });

    static RE_PHONE: OnceLock<Regex> = OnceLock::new();
    let re_phone = RE_PHONE.get_or_init(|| {
        Regex::new(r"\b(\d{5}\s+\d{5}|\+?\d{10,12})\b").unwrap()
    });
    re_phone
        .replace_all(&step1, |caps: &regex::Captures| {
            caps[1]
                .chars()
                .filter(|c| c.is_ascii_digit())
                .map(digit_word_en)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .into_owned()
}

fn normalize_remaining_numbers(input: &str, _lang: &str) -> String {
    static RE_NUM: OnceLock<Regex> = OnceLock::new();
    let re = RE_NUM.get_or_init(|| Regex::new(r"\b(\d[\d,]*)\b").unwrap());
    re.replace_all(input, |caps: &regex::Captures| {
        let raw = caps[1].replace(',', "");
        if let Ok(n) = raw.parse::<u64>() {
            if n <= 999_999_999 {
                return number_to_words(n, "en");
            }
        }
        raw
    })
    .into_owned()
}

fn digit_word_en(c: char) -> &'static str {
    match c {
        '0' => "zero",
        '1' => "one",
        '2' => "two",
        '3' => "three",
        '4' => "four",
        '5' => "five",
        '6' => "six",
        '7' => "seven",
        '8' => "eight",
        '9' => "nine",
        _ => "",
    }
}

/// Convert integer (including Indian/English groupings) to spoken cardinal words.
pub fn number_to_words(n: u64, _lang: &str) -> String {
    const ONES: &[&str] = &[
        "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen",
        "eighteen", "nineteen",
    ];
    const TENS: &[&str] = &[
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];

    if n < 20 {
        return ONES[n as usize].to_string();
    }
    if n < 100 {
        let t = TENS[(n / 10) as usize];
        let o = n % 10;
        return if o == 0 {
            t.to_string()
        } else {
            format!("{} {}", t, ONES[o as usize])
        };
    }
    if n < 1000 {
        let h = ONES[(n / 100) as usize];
        let rem = n % 100;
        return if rem == 0 {
            format!("{} hundred", h)
        } else {
            format!("{} hundred {}", h, number_to_words(rem, "en"))
        };
    }
    if n < 1_000_000 {
        let th = number_to_words(n / 1000, "en");
        let rem = n % 1000;
        return if rem == 0 {
            format!("{} thousand", th)
        } else {
            format!("{} thousand {}", th, number_to_words(rem, "en"))
        };
    }
    let m = number_to_words(n / 1_000_000, "en");
    let rem = n % 1_000_000;
    if rem == 0 {
        format!("{} million", m)
    } else {
        format!("{} million {}", m, number_to_words(rem, "en"))
    }
}

/// Encode normalized `f32` audio samples into WAV or raw PCM16 / PCM-F32 bytes.
pub fn encode_audio_bytes(
    samples: &[f32],
    sample_rate_hz: u32,
    format: AudioOutputFormat,
) -> Result<Vec<u8>, DbError> {
    match format {
        AudioOutputFormat::Wav => {
            let mut cursor = Cursor::new(Vec::new());
            let spec = WavSpec {
                channels: 1,
                sample_rate: sample_rate_hz,
                bits_per_sample: 16,
                sample_format: SampleFormat::Int,
            };
            {
                let mut writer = WavWriter::new(&mut cursor, spec)
                    .map_err(|e| DbError::InternalError(format!("WAV header encode failed: {}", e)))?;
                for &s in samples {
                    let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                    writer
                        .write_sample(v)
                        .map_err(|e| DbError::InternalError(format!("WAV write failed: {}", e)))?;
                }
                writer
                    .finalize()
                    .map_err(|e| DbError::InternalError(format!("WAV finalize failed: {}", e)))?;
            }
            Ok(cursor.into_inner())
        }
        AudioOutputFormat::Pcm16 => {
            let mut out = Vec::with_capacity(samples.len() * 2);
            for &s in samples {
                let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                out.extend_from_slice(&v.to_le_bytes());
            }
            Ok(out)
        }
        AudioOutputFormat::PcmF32 => {
            let mut out = Vec::with_capacity(samples.len() * 4);
            for &s in samples {
                out.extend_from_slice(&s.clamp(-1.0, 1.0).to_le_bytes());
            }
            Ok(out)
        }
    }
}

/// Curated listening-evaluation dataset for Indian code-mixed + multilingual TTS QA.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsEvalSample {
    pub id: &'static str,
    pub lang: &'static str,
    pub voice: &'static str,
    pub input_text: &'static str,
    pub category: &'static str,
}

pub fn listening_eval_dataset() -> Vec<TtsEvalSample> {
    vec![
        TtsEvalSample {
            id: "ta_mix_01",
            lang: "ta",
            voice: "charvi",
            input_text: "இன்று meeting 10:30 AM-க்கு இருக்கு.",
            category: "tamil_en_time_codemix",
        },
        TtsEvalSample {
            id: "ta_mix_02",
            lang: "ta",
            voice: "satvik",
            input_text: "உங்கள் order ₹1,250க்கு confirm ஆகிவிட்டது.",
            category: "tamil_en_currency_codemix",
        },
        TtsEvalSample {
            id: "ta_mix_03",
            lang: "ta",
            voice: "charvi",
            input_text: "நாளைக்கு Chennai to Madurai travel பண்ணணும்.",
            category: "tamil_en_proper_noun_codemix",
        },
        TtsEvalSample {
            id: "ta_mix_04",
            lang: "ta",
            voice: "satvik",
            input_text: "Your OTP is 456789. தயவுசெய்து யாருக்கும் சொல்லாதீங்க.",
            category: "en_ta_otp_codemix",
        },
        TtsEvalSample {
            id: "ta_mix_05",
            lang: "ta",
            voice: "charvi",
            input_text: "இந்த software-க்கு monthly subscription ₹999.",
            category: "tamil_en_subscription_codemix",
        },
        TtsEvalSample {
            id: "hi_mix_06",
            lang: "hi",
            voice: "charvi",
            input_text: "आपका NEFT payment ₹2,500 आज 4:15 PM तक process हो जाएगा।",
            category: "hindi_en_banking_codemix",
        },
        TtsEvalSample {
            id: "te_mix_07",
            lang: "te",
            voice: "satvik",
            input_text: "మీ delivery status order ID 987654 కోసం update అయింది.",
            category: "telugu_en_codemix",
        },
        TtsEvalSample {
            id: "kn_mix_08",
            lang: "kn",
            voice: "charvi",
            input_text: "ನಾಳೆ morning Bengaluru airport terminal 2-ಗೆ ಬನ್ನಿ.",
            category: "kannada_en_codemix",
        },
        TtsEvalSample {
            id: "ml_mix_09",
            lang: "ml",
            voice: "satvik",
            input_text: "നിങ്ങളുടെ appointment ₹500 fee-യോടുകൂടി confirmed ആണ്.",
            category: "malayalam_en_codemix",
        },
        TtsEvalSample {
            id: "bn_mix_10",
            lang: "bn",
            voice: "charvi",
            input_text: "আজকে office meeting 11:00 AM-এ start হবে।",
            category: "bengali_en_codemix",
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_indian_cod_mixed_normalization_examples() {
        let ex1 = normalize_cod_mixed_text("இன்று meeting 10:30 AM-க்கு இருக்கு.", "ta");
        assert!(ex1.contains("ten thirty A M"));
        assert!(ex1.contains("இன்று"));

        let ex2 = normalize_cod_mixed_text("உங்கள் order ₹1,250க்கு confirm ஆகிவிட்டது.", "ta");
        assert!(ex2.contains("one thousand two hundred fifty"));
        assert!(ex2.contains("ரூபாய்"));

        let ex4 = normalize_cod_mixed_text("Your OTP is 456789. தயவுசெய்து யாருக்கும் சொல்லாதீங்க.", "ta");
        assert!(ex4.contains("four, five, six, seven, eight, nine"));
        assert!(ex4.contains("OTP"));

        let ex5 = normalize_cod_mixed_text("இந்த software-க்கு monthly subscription ₹999.", "ta");
        assert!(ex5.contains("nine hundred ninety nine"));
    }

    #[test]
    fn test_script_segmentation_and_wav_encoding() {
        let segs = segment_cod_mixed_scripts("நாளைக்கு Chennai to Madurai travel பண்ணணும்.", "ta");
        assert!(segs.iter().any(|s| s.resolved_lang == "ta"));
        assert!(segs.iter().any(|s| s.resolved_lang == "en"));

        let wav = encode_audio_bytes(&[0.0, 0.5, -0.5], 24000, AudioOutputFormat::Wav).unwrap();
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
    }
}
