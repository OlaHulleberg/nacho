# Nacho · Eager UI motion
Chromium • Web renderer • 42 animated AVIFs

[Source commit](https://github.com/OlaHulleberg/nacho/commit/574f80f0265433bea79a6d34711ca631a0c629fb) · Extract the ZIP and open **index.html** for the offline gallery. Open individual AVIFs in a browser that supports animated AVIF.

Captured from the Web renderer with a disposable hermetic profile and a controlled transport. Thread titles distinguish the two sample threads. Some variants use constructed snapshots or simulated outcomes, including the queue, running turn, list without navigation, retention tint, picker footer, and rejections. Animation timelines were stepped at 60 Hz, with holds added around input and response. These are visual comparisons, not latency measurements or native desktop recordings.

## Composer and transcript

Clip | Look for
--- | ---
[01 · First prompt](01-first-prompt.avif) | Watch the composer move from the welcome panel to the dock.
[02 · Existing conversation](02-in-thread.avif) | The preview enters above the dock. Check that the input stays put and the confirmed row arrives just once.
[03 · Rejected message](03-rejected-send.avif) | The draft returns without another trip to the bottom of the page.
[38 · Rejected first prompt](38-first-send-rejected.avif) | The composer returns to its starting position with the original text.
[37 · Portrait first prompt](37-compact-send.avif) | The same welcome-to-dock change at a narrow viewport.
[35 · Attachment tray](35-attachment-tray.avif) | Drop a PNG on the composer.
[29 · Attachment without text](29-media-only.avif) | Send just the image and then restore the tray on rejection.
[31 · Running turn](31-running-follow-up.avif) | Preview a follow-up and recover the draft when refused.

## Navigation and panes

Clip | Look for
--- | ---
[04 · Switch threads](04-switch-thread.avif) | Watch the sidebar selection, placeholder and destination as separate cues.
[05 · New thread](05-new-thread.avif) | Leave the transcript for the welcome screen.
[36 · Rejected navigation](36-switch-rejected.avif) | Return to the original thread and selection.
[42 · Portrait switch](42-compact-navigation.avif) | Navigate at a narrow viewport.
[30 · Reduced motion](30-reduced-motion.avif) | The same switch with the browser’s reduced motion preference set. Compare with 04.
[06 · Open settings](06-settings.avif) | Navigate from the profile menu.
[07 · Collapse sidebar](07-collapse-sidebar.avif) | Watch the transcript and dock re-center.
[08 · Expand sidebar](08-expand-sidebar.avif) | Make room for the thread list.
[34 · Open workbench](34-open-workbench.avif) | Open Changes beside the conversation.
[09 · Change workbench tab](09-workbench-tab.avif) | Move the selection from Changes to Files.
[10 · Close workbench](10-close-workbench.avif) | Restore the conversation width.
[16 · Dismiss search](16-dismiss-search.avif) | Close the overlay and return to the conversation.

## Threads and groups

Clip | Look for
--- | ---
[15 · Reorder pinned threads](15-pinned-order.avif) | Reorder by drop. Watch the labels cross.
[40 · Rejected reorder](40-reorder-rejected.avif) | The host declines the drop and the rows return.
[11 · Archive a thread](11-archive.avif) | Remove the inactive thread and show the Undo action.
[12 · Rejected archive](12-archive-rejected.avif) | Reverse the collapse into the same row.
[32 · Undo archive](32-undo-archive.avif) | Dismiss the undo notice and put the archived item back.
[13 · Expand archive](13-expand-archive.avif) | Replace the wait indicator with the archived thread.
[14 · Collapse archive](14-fold-archive.avif) | Fold the list beneath the heading.
[33 · Restore a thread](33-restore-thread.avif) | Move a thread out of the expanded archive.

## Selections and progress

Clip | Look for
--- | ---
[17 · Switch on](17-toggle.avif) | Change the system title bar setting.
[41 · Switch rollback](41-toggle-rejected.avif) | Restore the prior setting after rejection.
[18 · Choice cards](18-choice-rejected.avif) | Try a different attachment retention period and then return to the saved choice.
[19 · Filter segment](19-filter-segment.avif) | Change the plugin list filter from All to Active.
[28 · List selection](28-list-choice.avif) | Switch the highlighted search result, then revert.
[20 · Model choice](20-model.avif) | Close the menu on selection and update its trigger.
[21 · Side selection](21-permissions.avif) | Change permissions while keeping the menu open.
[22 · Pin a model](22-pin-model.avif) | Watch the star beside the current model.
[23 · Footer selection](23-footer-choice.avif) | Try a different reasoning level and revert.
[27 · Foreground wait](27-foreground-wait.avif) | Watch the top edge during refresh. The line indicates waiting, not completion.

## Follow-up queue

Clip | Look for
--- | ---
[24 · Move down](24-queue-order.avif) | Swap the order of two queued follow-ups.
[25 · Pause queue](25-queue-pause-rejected.avif) | Preview the paused header and then restore the active queue.
[26 · Remove one](26-queue-remove-rejected.avif) | Collapse one row and undo a rejected removal.
[39 · Clear all](39-clear-queue-rejected.avif) | Collapse the tray and restore it when refused.
