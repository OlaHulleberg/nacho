use serde::{Deserialize, Serialize};

pub(super) fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

pub(super) fn is_false(value: &bool) -> bool {
    !*value
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiTone {
    #[default]
    Default,
    Accent,
    Muted,
    Success,
    Warning,
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSize {
    Xs,
    #[default]
    Sm,
    Base,
    Lg,
    Xl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonVariant {
    Primary,
    SplitPrimary,
    SplitMenu,
    #[default]
    Secondary,
    Ghost,
    Icon,
    CompactIcon,
    CircleSend,
    CircleStop,
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceBg {
    #[default]
    Transparent,
    Canvas,
    Panel,
    Card,
    Hover,
    Code,
    Accent,
    AccentSoft,
    SuccessSoft,
    WarningSoft,
    DangerSoft,
    UserBubble,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BorderSide {
    All,
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Justify {
    Start,
    Center,
    End,
    Between,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    #[default]
    Vertical,
    Horizontal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimationKind {
    FadeIn,
    SlideUp,
    SlideDown,
    SlideLeft,
    SlideRight,
    ScaleIn,
    CollapseOut,
    Spin,
    Pulse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimationEasing {
    Linear,
    #[default]
    EaseOut,
    EaseInOut,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextMotion {
    pub token: String,
    pub effect: TextMotionKind,
    pub duration_ms: u32,
    pub tint: UiTone,
    #[serde(default, skip_serializing_if = "is_default")]
    pub delay_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextMotionKind {
    TintPulse,
    TintRise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitKind {
    #[default]
    Fade,
    SlideUp,
    SlideDown,
    SlideLeft,
    SlideRight,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionMatch {
    pub service: String,
    pub action_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitMotion {
    #[serde(default, skip_serializing_if = "is_default")]
    pub kind: ExitKind,
    pub duration_ms: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub collapse: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<ActionMatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnimationSpec {
    pub kind: AnimationKind,
    pub duration_ms: u32,
    #[serde(default, skip_serializing_if = "is_default")]
    pub easing: AnimationEasing,
    #[serde(default, skip_serializing_if = "is_false")]
    pub repeat: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub live: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowRegion {
    #[default]
    None,
    Drag,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontFamily {
    #[default]
    Sans,
    Serif,
    Mono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FontWeightSpec {
    #[default]
    Normal,
    Medium,
    Semibold,
    Bold,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NodeColors {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_bg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_border: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImageSourceSpec {
    Url { url: String },
    Asset { name: String },
    Base64 { mime_type: String, data_base64: String },
    Download { service: String, plugin_id: String, payload: serde_json::Value },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageFit {
    #[default]
    Contain,
    Cover,
    Fill,
    ScaleDown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImagePatchFrame {
    pub atlas_x: u16,
    pub atlas_y: u16,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImagePatchHold {
    pub frame: Option<u8>,
    pub hold_ms: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImagePatchAtlas {
    pub source_width: u16,
    pub source_height: u16,
    pub atlas_width: u16,
    pub atlas_height: u16,
    pub rgba_base64: String,
    pub frames: Vec<ImagePatchFrame>,
    pub timeline: Vec<ImagePatchHold>,
}

impl ImagePatchAtlas {
    fn valid_pixels(&self) -> bool {
        let pixels = u64::from(self.atlas_width) * u64::from(self.atlas_height);
        let source = u64::from(self.source_width) * u64::from(self.source_height);
        let data = self.rgba_base64.as_bytes();
        if pixels == 0 || source == 0 || (pixels + source) * 4 > 4 * 1024 * 1024 {
            return false;
        }
        if data.len() > 256 * 1024 || data.len() as u64 != (pixels * 4).div_ceil(3) * 4 {
            return false;
        }
        let padding = match pixels % 3 {
            1 => 2,
            2 => 1,
            _ => 0,
        };
        let (payload, suffix) = data.split_at(data.len() - padding);
        let canonical = match padding {
            2 => payload.last().is_some_and(|b| b"AQgw".contains(b)),
            1 => payload.last().is_some_and(|b| b"AEIMQUYcgkosw048".contains(b)),
            _ => true,
        };
        canonical
            && suffix.iter().all(|b| *b == b'=')
            && payload
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    }

    fn contains_frame(&self, frame: &ImagePatchFrame) -> bool {
        let fits = |start: u16, size: u16, limit: u16| {
            size > 0 && start.checked_add(size).is_some_and(|end| end <= limit)
        };
        fits(frame.atlas_x, frame.width, self.atlas_width)
            && fits(frame.atlas_y, frame.height, self.atlas_height)
            && fits(frame.x, frame.width, self.source_width)
            && fits(frame.y, frame.height, self.source_height)
    }

    fn is_valid(&self) -> bool {
        (1..=16).contains(&self.frames.len())
            && (1..=300).contains(&self.timeline.len())
            && self.frames.iter().all(|frame| self.contains_frame(frame))
            && self.timeline.iter().all(|hold| {
                hold.hold_ms >= 100
                    && hold
                        .frame
                        .is_none_or(|i| usize::from(i) < self.frames.len())
            })
            && self
                .timeline
                .iter()
                .map(|hold| u32::from(hold.hold_ms))
                .sum::<u32>()
                <= 30_000
            && self.valid_pixels()
    }
}

fn omit_atlas(atlas: &Option<Box<ImagePatchAtlas>>) -> bool {
    atlas.as_deref().is_none_or(|atlas| !atlas.is_valid())
}

fn read_atlas<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Box<ImagePatchAtlas>>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if value["frames"].as_array().is_none_or(|v| v.len() > 16)
        || value["timeline"].as_array().is_none_or(|v| v.len() > 300)
    {
        return Ok(None);
    }
    Ok(serde_json::from_value::<ImagePatchAtlas>(value)
        .ok()
        .filter(ImagePatchAtlas::is_valid)
        .map(Box::new))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PositionSpec {
    Relative,
    Absolute {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        top: Option<i16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        right: Option<i16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bottom: Option<i16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        left: Option<i16>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverflowMode {
    #[default]
    Auto,
    Visible,
    Hidden,
    ScrollX,
    ScrollY,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShadowSize {
    #[default]
    None,
    Sm,
    Md,
    Lg,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WidthResize {
    pub min_px: u16,
    pub max_px: u16,
    pub min_remaining_px: u16,
    pub default_px: u16,
    pub on_resize: super::UiActionTarget,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DragSpec {
    pub channel: String,
    #[serde(default)]
    pub payload: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropSpec {
    pub channel: String,
    pub service: String,
    #[serde(default)]
    pub plugin_id: String,
    pub action_id: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutTransition {
    pub duration_ms: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_action: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ActionPreview {
    Replace {
        on: Vec<ActionMatch>,
        replacement: super::UiNode,
    },
    Segments {
        selected: ButtonVariant,
        unselected: ButtonVariant,
    },
    Disclosure {
        on: ActionMatch,
        expanded: bool,
    },
    Reorder {
        earlier: Option<ActionMatch>,
        later: Option<ActionMatch>,
    },
    Navigate {
        on: Vec<ActionMatch>,
        placeholder: super::UiNode,
    },
    Choice {
        group: Option<String>,
        alternate: super::UiNode,
    },
    Unknown(serde_json::Value),
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum KnownActionPreview {
    Replace {
        on: Vec<ActionMatch>,
        replacement: super::UiNode,
    },
    Segments {
        selected: ButtonVariant,
        unselected: ButtonVariant,
    },
    Disclosure {
        on: ActionMatch,
        expanded: bool,
    },
    Reorder {
        #[serde(default)]
        earlier: Option<ActionMatch>,
        #[serde(default)]
        later: Option<ActionMatch>,
    },
    Navigate {
        on: Vec<ActionMatch>,
        placeholder: super::UiNode,
    },
    Choice {
        #[serde(default)]
        group: Option<String>,
        alternate: super::UiNode,
    },
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum KnownActionPreviewRef<'a> {
    Replace {
        on: &'a [ActionMatch],
        replacement: &'a super::UiNode,
    },
    Segments {
        selected: ButtonVariant,
        unselected: ButtonVariant,
    },
    Disclosure {
        on: &'a ActionMatch,
        expanded: bool,
    },
    Reorder {
        #[serde(skip_serializing_if = "Option::is_none")]
        earlier: Option<&'a ActionMatch>,
        #[serde(skip_serializing_if = "Option::is_none")]
        later: Option<&'a ActionMatch>,
    },
    Navigate {
        on: &'a [ActionMatch],
        placeholder: &'a super::UiNode,
    },
    Choice {
        #[serde(skip_serializing_if = "Option::is_none")]
        group: Option<&'a str>,
        alternate: &'a super::UiNode,
    },
}

impl From<KnownActionPreview> for ActionPreview {
    fn from(value: KnownActionPreview) -> Self {
        match value {
            KnownActionPreview::Replace { on, replacement } => Self::Replace { on, replacement },
            KnownActionPreview::Segments {
                selected,
                unselected,
            } => Self::Segments {
                selected,
                unselected,
            },
            KnownActionPreview::Disclosure { on, expanded } => Self::Disclosure { on, expanded },
            KnownActionPreview::Reorder { earlier, later } => Self::Reorder { earlier, later },
            KnownActionPreview::Navigate { on, placeholder } => Self::Navigate { on, placeholder },
            KnownActionPreview::Choice { group, alternate } => Self::Choice { group, alternate },
        }
    }
}

impl Serialize for ActionPreview {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Replace { on, replacement } => KnownActionPreviewRef::Replace {
                on,
                replacement,
            }
            .serialize(serializer),
            Self::Segments {
                selected,
                unselected,
            } => KnownActionPreviewRef::Segments {
                selected: *selected,
                unselected: *unselected,
            }
            .serialize(serializer),
            Self::Disclosure { on, expanded } => KnownActionPreviewRef::Disclosure {
                on,
                expanded: *expanded,
            }
            .serialize(serializer),
            Self::Reorder { earlier, later } => KnownActionPreviewRef::Reorder {
                earlier: earlier.as_ref(),
                later: later.as_ref(),
            }
            .serialize(serializer),
            Self::Navigate { on, placeholder } => KnownActionPreviewRef::Navigate {
                on,
                placeholder,
            }
            .serialize(serializer),
            Self::Choice { group, alternate } => KnownActionPreviewRef::Choice {
                group: group.as_deref(),
                alternate,
            }
            .serialize(serializer),
            Self::Unknown(value) => value.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ActionPreview {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(
            serde_json::from_value::<KnownActionPreview>(value.clone())
                .map(Self::from)
                .unwrap_or(Self::Unknown(value)),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelHandoff {
    pub target_id: String,
    pub duration_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubmitPreview {
    pub service: String,
    pub action_id: String,
    pub field_id: String,
    pub text_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_prefix: Option<String>,
    pub replacement: super::UiNode,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CompactPane {
    pub label: String,
    pub icon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_selection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<CompactPlacement>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismiss_on: Vec<ActionMatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back: Option<super::UiActionTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<super::UiActionTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactPlacement {
    Drawer,
    Page,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UiMediaRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_width: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_height: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding_x: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding_y: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width_px: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub axis: Option<Axis>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NodeStyle {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<UiMediaRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_pane: Option<Box<CompactPane>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_actions: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_viewport_height: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_fade_left: Option<u8>,
    #[serde(
        default,
        deserialize_with = "read_atlas",
        skip_serializing_if = "omit_atlas"
    )]
    pub image_patch_atlas: Option<Box<ImagePatchAtlas>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lightbox_group: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_transition: Option<Box<LayoutTransition>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_handoff: Option<Box<LabelHandoff>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submit_preview: Option<Box<SubmitPreview>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_preview: Option<Box<ActionPreview>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_form: Option<Box<super::LocalForm>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_family: Option<FontFamily>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_action: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub axis: Axis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resize_width: Option<Box<WidthResize>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height_pct: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_height: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding_x: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub padding_y: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flex_grow: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<SurfaceBg>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<BorderSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<Align>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub justify: Option<Justify>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub animation: Option<AnimationSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit: Option<Box<ExitMotion>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_motion: Option<Box<TextMotion>>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub center_x: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub full_height: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_timestamp_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_card: Option<Box<super::HoverCard>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reveal_on_hover_group: Option<String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub window_region: WindowRegion,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colors: Option<NodeColors>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<PositionSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overflow: Option<OverflowMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z_index: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<ShadowSize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drag: Option<DragSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drop: Option<DropSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuPlacement {
    #[default]
    Bottom,
    Top,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropdownTriggerStyle {
    #[default]
    Default,
    Profile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    #[default]
    Context,
    Add,
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    #[serde(default, skip_serializing_if = "is_default")]
    pub kind: DiffLineKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_no: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuDivider {
    #[default]
    None,
    Before,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropdownPin {
    #[serde(default, skip_serializing_if = "is_false")]
    pub pinned: bool,
    #[serde(default)]
    pub action_id: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropdownItemDetail {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropdownItem {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subgroup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subgroup_icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<DropdownItemDetail>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub divider: MenuDivider,
    #[serde(default, skip_serializing_if = "is_false")]
    pub active: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub tone: UiTone,
    #[serde(default)]
    pub service: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plugin_id: String,
    #[serde(default)]
    pub action_id: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub payload: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<DropdownPin>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropdownSegmentOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub icon: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub active: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub disabled: bool,
    #[serde(default)]
    pub service: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plugin_id: String,
    #[serde(default)]
    pub action_id: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropdownSegmentPicker {
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<DropdownSegmentOption>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropdownAction {
    pub id: String,
    pub icon: String,
    pub tooltip: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub spin_while_pending: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep_open: bool,
    #[serde(default)]
    pub service: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plugin_id: String,
    pub action_id: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DropdownSidePanel {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<DropdownItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer_picker: Option<DropdownSegmentPicker>,
}

