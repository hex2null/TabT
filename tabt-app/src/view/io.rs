use super::{dispatch, TermView};
use objc2::{rc::Retained, ClassType, DeclaredClass};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ffi::c_void,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    rc::Rc,
};

const MAX_PENDING: usize = 4 * 1024 * 1024;

extern "C" {
    fn NSBeep();
}

pub(super) fn reject() {
    unsafe { NSBeep() }
}

pub(super) fn paste(text: &str, bracketed: bool) -> Option<Vec<u8>> {
    if text.len() > MAX_PENDING - 12
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return None;
    }
    Some(if bracketed {
        format!("\x1b[200~{text}\x1b[201~").into_bytes()
    } else {
        text.as_bytes().to_vec()
    })
}

// Both sources and their cancellation handlers run on the main queue.
// Each source owns one Rc until cancellation completes, keeping the view
// and descriptor alive even when a read callback ends its own session.
pub(super) struct Channel {
    view: Retained<TermView>,
    fd: OwnedFd,
    reader: dispatch::Source,
    writer: dispatch::Source,
    writing: Cell<bool>,
    closed: Cell<bool>,
    pending: RefCell<VecDeque<u8>>,
}

pub struct ReaderToken(Rc<Channel>);

impl Drop for ReaderToken {
    fn drop(&mut self) {
        let ch = &self.0;
        ch.closed.set(true);
        unsafe {
            if !ch.writing.get() {
                dispatch::dispatch_resume(ch.writer);
            }
            for source in [ch.reader, ch.writer] {
                dispatch::dispatch_source_cancel(source);
                dispatch::dispatch_release(source);
            }
        }
    }
}

impl TermView {
    pub fn has_pending_input(&self) -> bool {
        self.ivars()
            .channel
            .borrow()
            .upgrade()
            .is_some_and(|ch| !ch.pending.borrow().is_empty())
    }

    pub(super) fn enqueue(&self, bytes: &[u8]) {
        let Some(ch) = self.ivars().channel.borrow().upgrade() else {
            return;
        };
        if ch.closed.get() || bytes.is_empty() {
            return;
        }
        let mut q = ch.pending.borrow_mut();
        if bytes.len() > MAX_PENDING - q.len() {
            reject();
            return;
        }
        q.extend(bytes);
        if !ch.writing.replace(true) {
            unsafe { dispatch::dispatch_resume(ch.writer) };
        }
    }
}

extern "C" fn write_ready(ctx: *mut c_void) {
    let ch = unsafe { &*ctx.cast::<Channel>() };
    if ch.closed.get() {
        return;
    }
    let mut q = ch.pending.borrow_mut();
    let (first, _) = q.as_slices();
    let n = unsafe {
        libc::write(
            ch.fd.as_raw_fd(),
            first.as_ptr().cast(),
            first.len().min(65536),
        )
    };
    if n > 0 {
        q.drain(..n as usize);
    } else if n == 0
        || !matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EAGAIN | libc::EINTR)
        )
    {
        q.clear();
        reject();
    }
    if q.is_empty() {
        if q.capacity() > 65536 {
            *q = VecDeque::new();
        }
        unsafe { dispatch::dispatch_suspend(ch.writer) };
        ch.writing.set(false);
    }
}

extern "C" fn read_ready(ctx: *mut c_void) {
    let ch = unsafe { &*ctx.cast::<Channel>() };
    if !ch.closed.get() {
        ch.view.on_readable();
    }
}

extern "C" fn cancel(ctx: *mut c_void) {
    unsafe { drop(Rc::from_raw(ctx.cast::<Channel>())) };
}

pub fn attach_reader(view: &TermView) -> ReaderToken {
    let fd = view.ivars().master_fd.get();
    unsafe {
        let queue = &dispatch::_dispatch_main_q as *const _ as *mut _;
        let create = |ty| dispatch::dispatch_source_create(ty, fd as usize, 0, queue);
        let ch = Rc::new(Channel {
            view: view.retain(),
            fd: OwnedFd::from_raw_fd(fd),
            reader: create(&dispatch::_dispatch_source_type_read),
            writer: create(&dispatch::_dispatch_source_type_write),
            writing: Cell::new(false),
            closed: Cell::new(false),
            pending: RefCell::default(),
        });
        *view.ivars().channel.borrow_mut() = Rc::downgrade(&ch);
        for source in [ch.reader, ch.writer] {
            dispatch::dispatch_set_context(source, Rc::into_raw(ch.clone()) as *mut c_void);
            dispatch::dispatch_source_set_cancel_handler_f(source, cancel);
        }
        dispatch::dispatch_source_set_event_handler_f(ch.reader, read_ready);
        dispatch::dispatch_source_set_event_handler_f(ch.writer, write_ready);
        dispatch::dispatch_resume(ch.reader);
        ReaderToken(ch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paste_preserves_unicode_but_rejects_embedded_controls() {
        assert_eq!(
            paste("中文\t\n", true).unwrap(),
            "\x1b[200~中文\t\n\x1b[201~".as_bytes()
        );
        assert!(paste("\x1b[201~", true).is_none());
        assert!(paste("\u{9b}", false).is_none());
        assert!(paste(&"a".repeat(MAX_PENDING), true).is_none());
    }
}
