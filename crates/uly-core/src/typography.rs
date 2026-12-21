//! Multilingual typography profiles and the per-section typography plan.
//!
//! Three ownership layers decide how a section is set:
//!
//! 1. **Publication styles** — sanitized EPUB CSS in `@layer publisher`.
//! 2. **Reader profile defaults** — language/writing-system defaults in
//!    `@layer reader.base` (this module picks the profile and emits its tokens).
//! 3. **User explicit preferences** — settings the user actually changed, in
//!    `@layer reader.user`, which outrank both publisher CSS and profile defaults.
//!
//! The frontend never branches on language: it applies the tokens and override
//! markers from [`TypographyPlan`] and lets CSS cascade resolve the rest.

use serde::{Deserialize, Serialize};

use crate::{font_stacks_for, FontStacks, ReaderSettings};

/// Language profile identity. `Und` is the neutral fallback for missing,
/// malformed, or unsupported language tags (never Chinese by assumption).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TypographyProfileId {
    ZhHans,
    ZhHant,
    Ja,
    En,
    Und,
}

impl TypographyProfileId {
    pub fn as_str(self) -> &'static str {
        match self {
            TypographyProfileId::ZhHans => "zh_hans",
            TypographyProfileId::ZhHant => "zh_hant",
            TypographyProfileId::Ja => "ja",
            TypographyProfileId::En => "en",
            TypographyProfileId::Und => "und",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TextAlign {
    Start,
    End,
    Left,
    Right,
    Center,
    Justify,
}

impl TextAlign {
    pub fn as_css(self) -> &'static str {
        match self {
            TextAlign::Start => "start",
            TextAlign::End => "end",
            TextAlign::Left => "left",
            TextAlign::Right => "right",
            TextAlign::Center => "center",
            TextAlign::Justify => "justify",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineBreakMode {
    Auto,
    Strict,
}

impl LineBreakMode {
    pub fn as_css(self) -> &'static str {
        match self {
            LineBreakMode::Auto => "auto",
            LineBreakMode::Strict => "strict",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HyphensMode {
    Manual,
    Auto,
}

impl HyphensMode {
    pub fn as_css(self) -> &'static str {
        match self {
            HyphensMode::Manual => "manual",
            HyphensMode::Auto => "auto",
        }
    }
}

/// Which reader settings are explicit user choices rather than inherited
/// profile defaults. Missing fields deserialize as `false`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypographyOverrides {
    pub font: bool,
    pub line_height: bool,
    pub paragraph_gap: bool,
    pub paragraph_indent: bool,
    pub text_align: bool,
    pub letter_spacing: bool,
}

/// Resolved fonts and layout knobs for one language profile. These are the
/// reader defaults; valid publisher CSS and explicit user preferences may
/// override individual properties downstream.
#[derive(Debug, Clone, Serialize)]
pub struct TypographyProfile {
    pub id: TypographyProfileId,
    pub line_height: f32,
    pub paragraph_gap_em: f32,
    pub paragraph_indent_em: f32,
    pub letter_spacing_em: f32,
    pub text_align: TextAlign,
    pub line_break: LineBreakMode,
    pub hyphens: HyphensMode,
    pub hanging_punctuation: bool,
    pub font_stacks: FontStacks,
}

/// Concrete typography plan for the current section, computed in Rust and
/// consumed by the frontend as CSS custom properties + override markers.
///
/// Precedence encoded by the plan and the stylesheet layers:
/// user explicit preference > valid publisher style > profile default.
#[derive(Debug, Clone, Serialize)]
pub struct TypographyPlan {
    pub profile: TypographyProfileId,
    pub font_size_px: f32,
    pub line_height: f32,
    pub paragraph_gap_em: f32,
    pub paragraph_indent_em: f32,
    pub letter_spacing_em: f32,
    pub text_align: TextAlign,
    pub line_break: LineBreakMode,
    pub hyphens: HyphensMode,
    pub hanging_punctuation: bool,
    pub font_stacks: FontStacks,
    /// Which properties the user set explicitly. The frontend turns these into
    /// `ul-user-*` classes on `.ul-flow`; CSS in `@layer reader.user` then
    /// overrides publisher styles for exactly those properties.
    pub user_overrides: TypographyOverrides,
}

/// Map a BCP 47-style language tag to a typography profile.
///
/// - `zh` with script `Hans`/`Hant` follows the script (script wins over region).
/// - `zh` without script uses region: TW/HK/MO -> Traditional, otherwise Simplified.
/// - `zh` with another script (e.g. `zh-Latn`) and tags with any other primary
///   language/subtag shape fall back to the neutral `Und` profile.
/// - Missing, empty, `und`, or malformed tags also resolve to `Und`.
pub fn resolve_profile_id(lang: Option<&str>) -> TypographyProfileId {
    let Some(raw) = lang else {
        return TypographyProfileId::Und;
    };
    let tag = raw.trim();
    if tag.is_empty() {
        return TypographyProfileId::Und;
    }
    let mut parts = tag.split(['-', '_']).filter(|p| !p.is_empty());
    let Some(primary) = parts.next() else {
        return TypographyProfileId::Und;
    };
    if !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return TypographyProfileId::Und;
    }
    let primary = primary.to_ascii_lowercase();
    let subtags: Vec<String> = parts
        .map(|p| {
            if p.bytes().all(|b| b.is_ascii_alphanumeric()) {
                p.to_ascii_lowercase()
            } else {
                String::new()
            }
        })
        .collect();
    if subtags.iter().any(|s| s.is_empty()) {
        return TypographyProfileId::Und;
    }
    match primary.as_str() {
        "und" => TypographyProfileId::Und,
        "zh" => {
            // Script subtag (4 ASCII letters) decides first.
            let mut script = None;
            let mut region = None;
            for subtag in &subtags {
                if subtag.len() == 4 && subtag.bytes().all(|b| b.is_ascii_alphabetic()) {
                    if script.is_none() {
                        script = Some(subtag.as_str());
                    }
                } else if (subtag.len() == 2 && subtag.bytes().all(|b| b.is_ascii_alphabetic()))
                    || (subtag.len() == 3 && subtag.bytes().all(|b| b.is_ascii_digit()))
                {
                    if region.is_none() {
                        region = Some(subtag.as_str());
                    }
                }
            }
            match script {
                Some("hant") => TypographyProfileId::ZhHant,
                Some("hans") => TypographyProfileId::ZhHans,
                // A non-Han script (e.g. zh-Latn) is not a Han vertical/running
                // typography context; stay neutral rather than guessing.
                Some(_) => TypographyProfileId::Und,
                None => match region {
                    Some("tw") | Some("hk") | Some("mo") => TypographyProfileId::ZhHant,
                    _ => TypographyProfileId::ZhHans,
                },
            }
        }
        "ja" => TypographyProfileId::Ja,
        "en" => TypographyProfileId::En,
        _ => TypographyProfileId::Und,
    }
}

fn japanese_stacks() -> FontStacks {
    FontStacks {
        latin_cjk: "\"Uly Latin Serif\", \"Hiragino Mincho ProN\", \"Yu Mincho\", \"Uly Source Serif\", \"Noto Serif CJK JP\", \"Songti SC\", serif".into(),
        traditional: "\"Uly Latin Serif\", \"Hiragino Mincho ProN\", \"Yu Mincho\", \"Uly Source Serif\", \"Noto Serif CJK JP\", \"Songti TC\", serif".into(),
        quote: "\"Uly Latin Serif\", \"Kaiti SC\", \"STKaiti\", \"Kaiti TC\", \"Hiragino Mincho ProN\", \"Yu Mincho\", \"Songti SC\", serif".into(),
        heading: "\"Uly Latin Serif\", \"Hiragino Mincho ProN\", \"Yu Mincho\", \"Uly Source Serif\", \"Noto Serif CJK JP\", \"Songti SC\", serif".into(),
        mono: "\"SF Mono\", \"Menlo\", \"Hiragino Mincho ProN\", \"Yu Mincho\", monospace".into(),
    }
}

fn english_stacks() -> FontStacks {
    FontStacks {
        latin_cjk: "\"Uly Latin Serif\", \"Charter\", \"Iowan Old Style\", \"Baskerville\", \"Georgia\", \"Times New Roman\", \"Uly Source Serif\", \"Songti SC\", serif".into(),
        traditional: "\"Uly Latin Serif\", \"Charter\", \"Iowan Old Style\", \"Baskerville\", \"Georgia\", \"Times New Roman\", \"Uly Source Serif\", \"Songti TC\", \"Songti SC\", serif".into(),
        quote: "\"Uly Latin Serif\", \"Iowan Old Style\", \"Baskerville\", \"Georgia\", \"Kaiti SC\", \"Songti SC\", serif".into(),
        heading: "\"Uly Latin Serif\", \"Charter\", \"Iowan Old Style\", \"Baskerville\", \"Georgia\", \"Times New Roman\", \"Songti SC\", serif".into(),
        mono: "\"SF Mono\", \"Menlo\", \"Songti SC\", monospace".into(),
    }
}

/// Built-in profile defaults. Chinese profiles keep the current editorial
/// baseline; Japanese and English adjust indentation, rhythm, alignment and
/// line breaking; `Und` stays neutral (no first-line indent, ragged-right,
/// no automatic hyphenation).
pub fn profile_for_id(id: TypographyProfileId) -> TypographyProfile {
    match id {
        TypographyProfileId::ZhHans => TypographyProfile {
            id,
            line_height: 1.9,
            paragraph_gap_em: 0.6,
            paragraph_indent_em: 2.0,
            letter_spacing_em: 0.03,
            text_align: TextAlign::Justify,
            line_break: LineBreakMode::Strict,
            hyphens: HyphensMode::Manual,
            hanging_punctuation: true,
            font_stacks: font_stacks_for("songti"),
        },
        TypographyProfileId::ZhHant => {
            let mut stacks = font_stacks_for("songti");
            // Preserve the existing Traditional Chinese font preference:
            // Songti TC leads the CJK part of the body stack.
            stacks.latin_cjk = "\"Uly Latin Serif\", \"Songti TC\", \"Songti SC\", \"Uly Source Serif\", \"STSong\", \"PingFang TC\", serif".into();
            stacks.heading = "\"Uly Latin Serif\", \"Songti TC\", \"Songti SC\", \"Uly Source Serif\", \"STSong\", serif".into();
            TypographyProfile {
                id,
                line_height: 1.9,
                paragraph_gap_em: 0.6,
                paragraph_indent_em: 2.0,
                letter_spacing_em: 0.03,
                text_align: TextAlign::Justify,
                line_break: LineBreakMode::Strict,
                hyphens: HyphensMode::Manual,
                hanging_punctuation: true,
                font_stacks: stacks,
            }
        }
        TypographyProfileId::Ja => TypographyProfile {
            id,
            line_height: 1.8,
            paragraph_gap_em: 0.0,
            paragraph_indent_em: 1.0,
            letter_spacing_em: 0.0,
            text_align: TextAlign::Justify,
            line_break: LineBreakMode::Strict,
            hyphens: HyphensMode::Manual,
            hanging_punctuation: true,
            font_stacks: japanese_stacks(),
        },
        TypographyProfileId::En => TypographyProfile {
            id,
            line_height: 1.65,
            paragraph_gap_em: 0.8,
            paragraph_indent_em: 0.0,
            letter_spacing_em: 0.0,
            text_align: TextAlign::Start,
            line_break: LineBreakMode::Auto,
            hyphens: HyphensMode::Manual,
            hanging_punctuation: false,
            font_stacks: english_stacks(),
        },
        TypographyProfileId::Und => TypographyProfile {
            id,
            line_height: 1.8,
            paragraph_gap_em: 0.7,
            paragraph_indent_em: 0.0,
            letter_spacing_em: 0.0,
            text_align: TextAlign::Start,
            line_break: LineBreakMode::Auto,
            hyphens: HyphensMode::Manual,
            hanging_punctuation: false,
            font_stacks: font_stacks_for("songti"),
        },
    }
}

pub fn profile_for_language(lang: Option<&str>) -> TypographyProfile {
    profile_for_id(resolve_profile_id(lang))
}

impl TypographyPlan {
    /// Resolve the effective typography plan for a section language.
    ///
    /// The language tag itself is resolved to a profile; an explicit user
    /// preference replaces only the properties the user actually changed.
    pub fn resolve(lang: Option<&str>, settings: &ReaderSettings) -> Self {
        let settings = settings.clone().normalized();
        let profile = profile_for_language(lang);
        let explicit = settings.typography_overrides.unwrap_or_default();

        let font_stacks = if explicit.font {
            font_stacks_for(&settings.font)
        } else {
            profile.font_stacks
        };
        let line_height = if explicit.line_height { settings.line_height } else { profile.line_height };
        let paragraph_gap_em = if explicit.paragraph_gap {
            settings.paragraph_gap_em
        } else {
            profile.paragraph_gap_em
        };
        let paragraph_indent_em = settings.paragraph_indent_em.unwrap_or(profile.paragraph_indent_em);
        let letter_spacing_em = if explicit.letter_spacing {
            settings.letter_spacing_em
        } else {
            profile.letter_spacing_em
        };
        let text_align = settings.text_align.unwrap_or(profile.text_align);

        Self {
            profile: profile.id,
            font_size_px: settings.font_size_px,
            line_height,
            paragraph_gap_em,
            paragraph_indent_em,
            letter_spacing_em,
            text_align,
            line_break: profile.line_break,
            hyphens: profile.hyphens,
            hanging_punctuation: profile.hanging_punctuation,
            font_stacks,
            user_overrides: TypographyOverrides {
                font: explicit.font,
                line_height: explicit.line_height,
                paragraph_gap: explicit.paragraph_gap,
                paragraph_indent: settings.paragraph_indent_em.is_some(),
                text_align: settings.text_align.is_some(),
                letter_spacing: explicit.letter_spacing,
            },
        }
    }
}
