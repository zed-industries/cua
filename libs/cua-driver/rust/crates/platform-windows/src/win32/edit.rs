// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Cua AI, Inc.

//! Text input for a classic EDIT control explicitly selected in a snapshot.

use anyhow::{bail, ensure, Result};
use windows::core::Interface;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::IUIAutomationElement;
use windows::Win32::UI::Controls::EM_REPLACESEL;
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetWindowLongW, SendMessageTimeoutW, ES_PASSWORD, ES_READONLY, GA_ROOT, GWL_STYLE,
    SMTO_ABORTIFHUNG, WM_SETTEXT,
};

use crate::uia::snapshot::RetainedElement;
use cua_driver_core::{
    action_record::{
        ActionEffect, ActionExecutionRecordBuilder, ActionTransport, ActualDelivery,
        RequestedDelivery,
    },
    protocol::ToolResult,
};

pub(crate) fn dispatched(detail: String, foreground_requested: bool) -> ToolResult {
    let requested = if foreground_requested {
        RequestedDelivery::Foreground
    } else {
        RequestedDelivery::Background
    };
    match ActionExecutionRecordBuilder::new(
        ActionEffect::Unverifiable,
        ActionTransport::WindowsPostMessage,
        requested,
    )
    .actual_delivery(ActualDelivery::Background)
    .detail(detail.clone())
    .build()
    {
        Ok(record) => ToolResult::text(detail).with_action_record(record),
        Err(err) => ToolResult::error(format!("Invalid native edit action record: {err:?}")),
    }
}

pub(crate) enum EditAction {
    Insert,
    Replace,
}

/// `false` means the provider isn't a native EDIT, not that a write was
/// attempted and failed. After dispatch, never replay against another HWND.
pub(crate) fn write(
    selected: &RetainedElement,
    pid: u32,
    window: u64,
    action: EditAction,
    value: &str,
) -> Result<bool> {
    if !selected.is_uia() {
        return Ok(false);
    }
    let ptr = selected.as_ptr() as *mut _;
    // The retained snapshot owns this reference throughout dispatch.
    let Some(element) = (unsafe { IUIAutomationElement::from_raw_borrowed(&ptr) }) else {
        return Ok(false);
    };
    let Ok(edit) = (unsafe { element.CurrentNativeWindowHandle() }) else {
        return Ok(false);
    };
    let raw = edit.0 as usize as u64;
    if raw == 0 || !crate::input::delivery::read_class_name(raw).eq_ignore_ascii_case("Edit") {
        return Ok(false);
    }
    ensure!(
        super::window_owner_pid(raw) == Some(pid)
            && super::window_owner_pid(window) == Some(pid)
            && unsafe { GetAncestor(edit, GA_ROOT) } == HWND(window as *mut _),
        "The selected edit control no longer belongs to the target window; take a fresh snapshot."
    );
    let style = unsafe { GetWindowLongW(edit, GWL_STYLE) };
    ensure!(
        style & (ES_READONLY | ES_PASSWORD) == 0,
        "The selected edit control is read-only or protected."
    );
    if let Some(reason) = crate::input::post_message_blocked_by_uipi(raw) {
        bail!("{reason}");
    }
    ensure!(
        !value.contains('\0'),
        "Native edit controls cannot accept embedded NUL."
    );
    let value = value
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n");
    let wide: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    let (message, param) = match action {
        EditAction::Insert => (EM_REPLACESEL, 1), // replace selection, retain undo
        EditAction::Replace => (WM_SETTEXT, 0),
    };
    let mut response = 0;
    // Both messages are system-marshalled across processes. Do not activate
    // the app or change the selection; EM_REPLACESEL uses the existing caret.
    let sent = unsafe {
        SendMessageTimeoutW(
            edit,
            message,
            WPARAM(param),
            LPARAM(wide.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut response),
        )
    };
    ensure!(
        sent.0 != 0,
        "Edit dispatch failed or timed out; observe the field before retrying."
    );
    ensure!(
        message != WM_SETTEXT || response != 0,
        "The edit control refused the replacement."
    );
    Ok(true)
}
