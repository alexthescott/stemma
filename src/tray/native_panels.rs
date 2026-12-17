//! The page's `alert()`, `confirm()` and `prompt()` as native dialogs in the window. wry's
//! WKWebView delegate leaves them out, and without them WebKit answers every one as cancelled
//! without showing anything. docs/ideas.md, "Native window".

use block2::Block;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSSecureTextField, NSTextField};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

/// Adds the three panels to the class of `webview`'s UI delegate (wry's, whose registered name
/// carries a version suffix), then hands `webview` its delegate again: WebKit reads which panels a
/// delegate offers only when the delegate is set. A method the class already has is left as it is.
pub fn install(webview: &AnyObject) {
    type Alert = extern "C-unwind" fn(
        &AnyObject,
        Sel,
        *mut AnyObject,
        &NSString,
        *mut AnyObject,
        &Block<dyn Fn()>,
    );
    type Confirm = extern "C-unwind" fn(
        &AnyObject,
        Sel,
        *mut AnyObject,
        &NSString,
        *mut AnyObject,
        &Block<dyn Fn(Bool)>,
    );
    type Prompt = extern "C-unwind" fn(
        &AnyObject,
        Sel,
        *mut AnyObject,
        &NSString,
        *const NSString,
        *mut AnyObject,
        &Block<dyn Fn(*const NSString)>,
    );
    // SAFETY: each function's arguments match the WKUIDelegate selector it is added under and the
    // type encoding beside it (object arguments and a block, returning void).
    unsafe {
        let delegate: *mut AnyObject = objc2::msg_send![webview, UIDelegate];
        let Some(owner) = delegate.as_ref() else {
            eprintln!("[window] the webview has no UI delegate");
            return;
        };
        eprintln!(
            "[window] delegate class {}",
            owner.class().name().to_string_lossy()
        );
        let class = owner.class() as *const AnyClass as *mut AnyClass;
        let alert: Imp = std::mem::transmute::<Alert, Imp>(alert);
        let confirm: Imp = std::mem::transmute::<Confirm, Imp>(confirm);
        let prompt: Imp = std::mem::transmute::<Prompt, Imp>(prompt);
        let added = [
            (
                sel!(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:),
                alert,
                c"v@:@@@@?",
            ),
            (
                sel!(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:),
                confirm,
                c"v@:@@@@?",
            ),
            (
                sel!(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:),
                prompt,
                c"v@:@@@@@?",
            ),
        ];
        for (name, imp, types) in added {
            let added = objc2::ffi::class_addMethod(class, name, imp, types.as_ptr());
            eprintln!("[window] add {name}: {}", added.as_bool());
        }
        let _: () = objc2::msg_send![webview, setUIDelegate: delegate];
    }
}

fn dialog(mtm: MainThreadMarker, message: &NSString, buttons: &[&str]) -> Retained<NSAlert> {
    let panel = NSAlert::new(mtm);
    panel.setMessageText(message);
    for b in buttons {
        panel.addButtonWithTitle(&NSString::from_str(b));
    }
    panel
}

extern "C-unwind" fn alert(
    _this: &AnyObject,
    _cmd: Sel,
    _webview: *mut AnyObject,
    message: &NSString,
    _frame: *mut AnyObject,
    done: &Block<dyn Fn()>,
) {
    eprintln!("[window] alert");
    if let Some(mtm) = MainThreadMarker::new() {
        dialog(mtm, message, &["OK"]).runModal();
    }
    done.call(());
}

extern "C-unwind" fn confirm(
    _this: &AnyObject,
    _cmd: Sel,
    _webview: *mut AnyObject,
    message: &NSString,
    _frame: *mut AnyObject,
    done: &Block<dyn Fn(Bool)>,
) {
    eprintln!("[window] confirm");
    let ok = MainThreadMarker::new().is_some_and(|mtm| {
        let t = std::time::Instant::now();
        let r = dialog(mtm, message, &["OK", "Cancel"]).runModal();
        eprintln!("[window] confirm answered {r} after {:?}", t.elapsed());
        r == NSAlertFirstButtonReturn
    });
    done.call((Bool::new(ok),));
}

extern "C-unwind" fn prompt(
    _this: &AnyObject,
    _cmd: Sel,
    _webview: *mut AnyObject,
    message: &NSString,
    default: *const NSString,
    _frame: *mut AnyObject,
    done: &Block<dyn Fn(*const NSString)>,
) {
    eprintln!("[window] prompt");
    let Some(mtm) = MainThreadMarker::new() else {
        done.call((std::ptr::null(),));
        return;
    };
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 24.0));
    // A question about a password gets a field that shows dots.
    let secret = message.to_string().to_lowercase().contains("password");
    let field: Retained<NSTextField> = if secret {
        Retained::into_super(NSSecureTextField::initWithFrame(
            NSSecureTextField::alloc(mtm),
            frame,
        ))
    } else {
        NSTextField::initWithFrame(NSTextField::alloc(mtm), frame)
    };
    // SAFETY: WebKit passes the default text as an NSString or nil.
    if let Some(text) = unsafe { default.as_ref() } {
        field.setStringValue(text);
    }
    let panel = dialog(mtm, message, &["OK", "Cancel"]);
    panel.setAccessoryView(Some(&field));
    panel.window().setInitialFirstResponder(Some(&field));
    if panel.runModal() == NSAlertFirstButtonReturn {
        let answer = field.stringValue();
        done.call((Retained::as_ptr(&answer),));
    } else {
        done.call((std::ptr::null(),));
    }
}
