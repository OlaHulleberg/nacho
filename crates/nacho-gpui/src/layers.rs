const CONTENT_Z_MAX: usize = 999;
pub(crate) const CHROME_OFFSET: usize = 1_000;
const DROPDOWN_OFFSET: usize = 2_000;
pub(crate) const DRAWER_BASE: usize = 3_000;
const OVERLAY_BASE: usize = 10_000;
const OVERLAY_STRIDE: usize = 10_000;
const MAX_OVERLAY_DEPTH: usize = 8;
pub(crate) const PREVIEW_INDICATOR_PRIORITY: usize = 100_000;
pub(crate) const WIDTH_DRAG_PRIORITY: usize = 101_000;
pub(crate) const CONTEXT_MENU_PRIORITY: usize = 102_000;
pub(crate) const LIGHTBOX_PRIORITY: usize = 103_000;
pub(crate) const CONNECTION_BANNER_PRIORITY: usize = 104_000;
pub(crate) const TOASTS_PRIORITY: usize = 105_000;

pub(crate) fn content_priority(base: usize, z_index: u16) -> Option<usize> {
    (z_index != 0).then(|| base + usize::from(z_index).min(CONTENT_Z_MAX))
}

pub(crate) fn dropdown_priority(base: usize) -> usize {
    base + DROPDOWN_OFFSET
}

pub(crate) fn overlay_priority(depth: usize) -> usize {
    OVERLAY_BASE + depth.min(MAX_OVERLAY_DEPTH - 1) * OVERLAY_STRIDE
}

#[test]
fn deferred_bands_are_strictly_ordered() {
    assert_eq!(content_priority(0, 0), None);
    assert_eq!(content_priority(0, 1), Some(1));
    assert_eq!(content_priority(0, u16::MAX), Some(CONTENT_Z_MAX));
    let mut priorities = vec![CONTENT_Z_MAX, CHROME_OFFSET, dropdown_priority(0)];
    for base in std::iter::once(DRAWER_BASE).chain((0..MAX_OVERLAY_DEPTH).map(overlay_priority)) {
        priorities.extend([
            base,
            content_priority(base, u16::MAX).unwrap(),
            dropdown_priority(base),
        ]);
    }
    assert_eq!(
        overlay_priority(usize::MAX),
        overlay_priority(MAX_OVERLAY_DEPTH - 1)
    );
    priorities.extend([
        PREVIEW_INDICATOR_PRIORITY,
        WIDTH_DRAG_PRIORITY,
        CONTEXT_MENU_PRIORITY,
        LIGHTBOX_PRIORITY,
        CONNECTION_BANNER_PRIORITY,
        TOASTS_PRIORITY,
    ]);
    assert!(priorities.windows(2).all(|pair| pair[0] < pair[1]));
}
