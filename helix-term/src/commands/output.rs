//! Streaming a shell command's output into a buffer.
//!
//! `:run` opens a buffer and appends the command's stdout and stderr as they arrive, so a
//! long-running program — a game, a server, a test watcher — can be followed live while its
//! output stays searchable and yankable like any other buffer. Closing the buffer kills the
//! command.

use std::{process::Stdio, time::Duration};

use anyhow::{ensure, Result};
use helix_core::{
    char_idx_at_visual_offset, visual_offset_from_anchor, visual_offset_from_block, Assoc, Range,
    Selection, Transaction,
};
use helix_event::register_hook;
use helix_stdx::shell::ShellKind;
use helix_view::{
    document::DEFAULT_LANGUAGE_NAME,
    editor::{Action, OutputProcess},
    events::DocumentDidClose,
    document::Document,
    view::{View, ViewPosition},
    DocumentId, Editor, ViewId,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    sync::{mpsc, oneshot},
};

use crate::{compositor, job};

/// How long output is held before being appended to the buffer. Long enough to coalesce the
/// bursts a chatty program produces into one edit, short enough to still read as live.
const FLUSH_INTERVAL: Duration = Duration::from_millis(100);

/// Output held beyond this is appended without waiting for the next flush.
const FLUSH_SIZE: usize = 32 * 1024;

/// How long a killed process is given to exit on `SIGTERM` before it is killed outright.
const TERM_GRACE: Duration = Duration::from_millis(200);

/// Runs `command` with the configured shell, streaming its output into a buffer.
///
/// Returns the buffer's id. Running a command whose buffer from a previous run is still open
/// reuses that buffer, replacing its contents, rather than leaving a buffer behind per run.
pub fn stream_to_buffer(cx: &mut compositor::Context, command: String) -> Result<DocumentId> {
    let shell = cx.editor.config().shell.clone();
    ensure!(!shell.is_empty(), "No shell set");

    let doc_id = open_buffer(cx.editor, &command);
    let (cancel, cancelled) = oneshot::channel();
    cx.editor.output_processes.insert(
        doc_id,
        OutputProcess {
            command: command.clone(),
            cancel: Some(cancel),
        },
    );

    tokio::spawn(stream(shell, command, doc_id, cancelled));

    Ok(doc_id)
}

/// Forgets the buffer's process, killing it if it is still running.
///
/// Dropping the cancellation sender is what the reader task waits on.
pub fn stop(editor: &mut Editor, doc_id: DocumentId) {
    editor.output_processes.remove(&doc_id);
}

/// Kills the process streaming into `doc_id`, leaving its buffer and output in place.
///
/// Returns whether a process was still running.
pub fn kill_process(editor: &mut Editor, doc_id: DocumentId) -> bool {
    editor
        .output_processes
        .get_mut(&doc_id)
        .is_some_and(|process| process.cancel.take().is_some())
}

/// Kills every running command, leaving their buffers and output in place.
///
/// Returns the commands that were killed.
pub fn kill_all(editor: &mut Editor) -> Vec<String> {
    editor
        .output_processes
        .values_mut()
        .filter(|process| process.cancel.is_some())
        .map(|process| {
            process.cancel = None;
            process.command.clone()
        })
        .collect()
}

/// The command streaming into `doc_id`, if it is still running.
pub fn running_command(editor: &Editor, doc_id: DocumentId) -> Option<&str> {
    let process = editor.output_processes.get(&doc_id)?;
    process.cancel.is_some().then_some(process.command.as_str())
}

pub fn register_hooks() {
    // A closed buffer has nothing left to stream into, so the command it was running is killed.
    register_hook!(move |event: &mut DocumentDidClose<'_>| {
        stop(event.editor, event.doc.id());
        Ok(())
    });
}

/// The buffer to stream into: the one a previous run of this command used if it is still open,
/// cleared for reuse, or a fresh one.
fn open_buffer(editor: &mut Editor, command: &str) -> DocumentId {
    // A buffer can go away without this module hearing about it, which would leave an entry
    // pointing at nothing to stream into.
    editor
        .output_processes
        .retain(|&doc_id, _| editor.documents.contains_key(&doc_id));

    let existing = editor
        .output_processes
        .iter()
        .find(|(_, process)| process.command == command)
        .map(|(&doc_id, _)| doc_id);

    match existing {
        Some(doc_id) => {
            // Drops the entry, killing the previous run.
            stop(editor, doc_id);
            clear(editor, doc_id);
            editor.switch(doc_id, Action::Replace);
            doc_id
        }
        None => {
            let doc_id = editor.new_file(Action::Replace);
            let label = format!("[run: {command}]");
            if let Some(doc) = editor.document_mut(doc_id) {
                doc.set_label(label);
            }
            // A new buffer holds one empty line; drop it so the output starts on the first.
            clear(editor, doc_id);
            set_language(editor, doc_id);
            doc_id
        }
    }
}

/// Highlights the output buffer as `editor.run-output-language`, so levels and timestamps in a
/// program's log stand out. The buffer has no path to detect a language from.
fn set_language(editor: &mut Editor, doc_id: DocumentId) {
    let language = editor.config().run_output_language.clone();
    let loader = editor.syn_loader.load_full();
    let Some(doc) = editor.document_mut(doc_id) else {
        return;
    };

    if language.is_empty() || language == DEFAULT_LANGUAGE_NAME {
        doc.set_language(None, &loader);
    } else if let Err(err) = doc.set_language_by_language_id(&language, &loader) {
        log::warn!("Cannot highlight the output buffer as {language}: {err}");
    }
}

fn clear(editor: &mut Editor, doc_id: DocumentId) {
    let Some(doc) = editor.document_mut(doc_id) else {
        return;
    };
    let transaction =
        Transaction::change(doc.text(), [(0, doc.text().len_chars(), None)].into_iter());
    apply(editor, doc_id, transaction);
}

/// Appends `text` to the end of the buffer.
fn append(editor: &mut Editor, doc_id: DocumentId, text: &str) {
    let Some(doc) = editor.document_mut(doc_id) else {
        return;
    };
    let end = doc.text().len_chars();
    let transaction = Transaction::change(doc.text(), [(end, end, Some(text.into()))].into_iter());
    apply(editor, doc_id, transaction);
}

/// Applies `transaction` to an output buffer and brings every view showing it up to date.
///
/// The change is committed to the buffer's history so that the buffer does not count as
/// modified: output arriving is not an unsaved edit, and closing the buffer must not need a
/// `:bc!`.
fn apply(editor: &mut Editor, doc_id: DocumentId, transaction: Transaction) {
    // A view whose cursor is at the end of the buffer follows the output; one scrolled back is
    // left where it is, so output can be read while more is still arriving. `:follow` turns that
    // off for a view, and jumps to the end when it turns it back on.
    let (tailing, frozen): (Vec<ViewId>, Vec<(ViewId, Selection, ViewPosition)>) = {
        let Some(doc) = editor.document(doc_id) else {
            return;
        };
        let end = doc.text().len_chars();
        let text = doc.text().slice(..);
        let changes = transaction.changes();
        let mut tailing = Vec::new();
        let mut frozen = Vec::new();
        for (&view_id, selection) in doc.selections().iter() {
            // The end is the character after the last one, or, when the output ends with a
            // newline, the newline itself: following keeps the cursor on the last line of text
            // rather than on the empty line below it.
            if selection.primary().cursor(text) + 1 < end {
                continue;
            }
            if editor
                .tree
                .try_get(view_id)
                .is_none_or(|view| view.follow_output)
            {
                tailing.push(view_id);
            } else {
                // Without following, the cursor at the end must stay at the end of the output
                // that was already there rather than being carried along by the insertion.
                let mapped = selection.clone().transform(|range| {
                    Range::new(
                        changes.map_pos(range.anchor, Assoc::Before),
                        changes.map_pos(range.head, Assoc::Before),
                    )
                });
                frozen.push((view_id, mapped, doc.view_offset(view_id)));
            }
        }
        (tailing, frozen)
    };

    let Some(doc) = editor.document_mut(doc_id) else {
        return;
    };
    let Some(&view_id) = doc.selections().keys().next() else {
        return;
    };
    // `apply` maps the selections of every view, so this is applied once no matter how many
    // views show the buffer.
    doc.apply(&transaction, view_id);

    let end = doc.text().len_chars();
    for view_id in &tailing {
        doc.set_selection(*view_id, Selection::point(end.saturating_sub(1)));
    }
    for (view_id, selection, _) in &frozen {
        doc.set_selection(*view_id, selection.clone());
    }

    // Output arriving is not an unsaved edit: commit it so the buffer doesn't count as modified
    // and can be closed without `:bc!`.
    let view = view_mut!(editor, view_id);
    let doc = doc_mut!(editor, &doc_id);
    doc.append_changes_to_history(view);
    doc.reset_modified();

    editor.sync_views(doc_id);

    // A view that isn't following keeps the position it was left at, even if its cursor is
    // close enough to the bottom for the scroll margin to have moved it.
    for (view_id, _, offset) in frozen {
        if let Some(doc) = editor.documents.get_mut(&doc_id) {
            doc.set_view_offset(view_id, offset);
        }
    }

    // Follow the output the way scrolling to the end by hand would: while it fits in the
    // window it is shown from the top and nothing moves, and once it overflows the last line
    // keeps the usual margin below it instead of sitting on the very bottom row.
    let scrolloff = editor.config().scrolloff;
    for view_id in tailing {
        let (Some(doc), Some(view)) = (
            editor.documents.get_mut(&doc_id),
            editor.tree.try_get(view_id),
        ) else {
            continue;
        };
        keep_at_end(doc, view, view_id, scrolloff);
    }
}

/// How many rows of the window are left free below the newest line while following. Enough to
/// show that the output ends here rather than continuing past the bottom of the window, and no
/// more: a whole scroll margin's worth reads as wasted space on a log.
const FOLLOW_MARGIN: usize = 2;

/// Puts `view_id`'s view at the end of its document: from the top while the whole thing fits,
/// and otherwise with a little space below the newest line.
pub(crate) fn keep_at_end(doc: &mut Document, view: &View, view_id: ViewId, scrolloff: usize) {
    let margin = scrolloff.clamp(1, FOLLOW_MARGIN) as u16;
    let offset = {
        let text = doc.text().slice(..);
        let viewport = view.inner_area(doc);
        let text_fmt = doc.text_format(viewport.width, None);
        let annotations = view.text_annotations(doc, None);
        let cursor = doc.selection(view_id).primary().cursor(text);
        let fits = visual_offset_from_anchor(
            text,
            0,
            cursor,
            &text_fmt,
            &annotations,
            viewport.height as usize,
        )
        .is_ok();
        let mut offset = if fits {
            ViewPosition::default()
        } else {
            let mut offset = doc.view_offset(view_id);
            let above = viewport.height.saturating_sub(1).saturating_sub(margin) as isize;
            (offset.anchor, offset.vertical_offset) = char_idx_at_visual_offset(
                text,
                cursor,
                -above,
                0,
                &text_fmt,
                &annotations,
            );
            offset
        };
        if !text_fmt.soft_wrap {
            let col = visual_offset_from_anchor(
                text,
                offset.anchor,
                cursor,
                &text_fmt,
                &annotations,
                viewport.height as usize,
            )
            .unwrap_or_else(|_| {
                visual_offset_from_block(text, offset.anchor, cursor, &text_fmt, &annotations)
            })
            .0
            .col;
            let width = viewport.width as usize;
            let left = scrolloff.min(width.saturating_sub(1) / 2);
            let right = scrolloff.min(width / 2);
            let last_col = offset.horizontal_offset + width.saturating_sub(1).saturating_sub(right);
            if col > last_col {
                offset.horizontal_offset += col - last_col;
            } else if col < offset.horizontal_offset + left {
                offset.horizontal_offset = col.saturating_sub(left);
            }
        }
        offset
    };
    doc.set_view_offset(view_id, offset);
}

/// Reads a command's output until it exits or the buffer is closed.
async fn stream(
    shell: Vec<String>,
    command: String,
    doc_id: DocumentId,
    mut cancelled: oneshot::Receiver<()>,
) {
    let mut child = match spawn(&shell, &command) {
        Ok(child) => child,
        Err(err) => {
            let message = format!("[could not run: {err}]\n");
            job::dispatch(move |editor, _| append(editor, doc_id, &message)).await;
            finished(doc_id).await;
            return;
        }
    };

    let (tx, mut rx) = mpsc::channel(64);
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(read(stdout, tx.clone()));
    }
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(read(stderr, tx.clone()));
    }
    // The pipes own the only other senders, so `rx` closes once both are at EOF.
    drop(tx);

    let mut pending = String::new();
    let mut flush = tokio::time::interval(FLUSH_INTERVAL);
    // The first tick resolves immediately, which would flush nothing.
    flush.tick().await;

    let killed = loop {
        tokio::select! {
            chunk = rx.recv() => match chunk {
                Some(chunk) => {
                    pending.push_str(&chunk);
                    if pending.len() >= FLUSH_SIZE {
                        let text = std::mem::take(&mut pending);
                        job::dispatch(move |editor, _| append(editor, doc_id, &text)).await;
                    }
                }
                None => break false,
            },
            _ = flush.tick(), if !pending.is_empty() => {
                let text = std::mem::take(&mut pending);
                job::dispatch(move |editor, _| append(editor, doc_id, &text)).await;
            }
            // Resolves when the process is killed: the buffer was closed, or `:kill` ran.
            _ = &mut cancelled => {
                kill(&mut child).await;
                break true;
            }
        }
    };

    if !pending.is_empty() {
        job::dispatch(move |editor, _| append(editor, doc_id, &pending)).await;
    }

    // The buffer is already gone when it was closed rather than `:kill`ed, in which case
    // appending this is simply a no-op.
    let status = if killed {
        "\n[killed]\n".to_string()
    } else {
        match child.wait().await {
            Ok(status) => match status.code() {
                Some(code) => format!("\n[exited with code {code}]\n"),
                None => "\n[terminated]\n".to_string(),
            },
            Err(err) => format!("\n[could not wait for the command: {err}]\n"),
        }
    };
    job::dispatch(move |editor, _| append(editor, doc_id, &status)).await;
    finished(doc_id).await;
}

/// Marks the process as exited, keeping the registry entry so a repeated run finds the buffer.
async fn finished(doc_id: DocumentId) {
    job::dispatch(move |editor, _| {
        if let Some(process) = editor.output_processes.get_mut(&doc_id) {
            process.cancel = None;
        }
    })
    .await;
}

fn spawn(shell: &[String], command: &str) -> std::io::Result<Child> {
    let mut process = Command::new(&shell[0]);
    process.args(&shell[1..]);
    match ShellKind::detect(&shell[0]).verbatim_command(command) {
        #[cfg(windows)]
        Some(command) => process.raw_arg(command),
        _ => process.arg(command),
    }
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    // Don't leave the command running if this task is ever dropped.
    .kill_on_drop(true);

    // Run the shell in its own session, without a controlling terminal, so an interactive shell
    // can't take the terminal from Helix. See `shell_impl_async`. It also makes the shell the
    // leader of a new process group, which `kill` uses to kill the command's own children.
    #[cfg(unix)]
    unsafe {
        process.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }

    process.spawn()
}

/// Terminates the command and everything it started.
async fn kill(child: &mut Child) {
    // The shell may have started the real program as a child of its own, so signal the whole
    // process group rather than just the shell. `spawn` puts it in its own group, so this
    // cannot reach anything else. Helix's own group is unaffected either way.
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        unsafe { libc::killpg(pid as i32, libc::SIGTERM) };
        // Give it a moment to exit on its own before insisting.
        if tokio::time::timeout(TERM_GRACE, child.wait()).await.is_ok() {
            return;
        }
        unsafe { libc::killpg(pid as i32, libc::SIGKILL) };
    }

    let _ = child.kill().await;
}

/// Forwards everything a pipe produces to `tx` as UTF-8 text.
async fn read(pipe: impl AsyncRead + Unpin, tx: mpsc::Sender<String>) {
    let mut pipe = pipe;
    let mut buf = [0u8; 8192];
    // A read can end in the middle of a multi-byte character; those bytes are decoded with the
    // next one instead of becoming replacement characters.
    let mut partial: Vec<u8> = Vec::new();

    loop {
        let read = match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };

        let bytes = if partial.is_empty() {
            &buf[..read]
        } else {
            partial.extend_from_slice(&buf[..read]);
            &partial[..]
        };

        let (text, rest) = match std::str::from_utf8(bytes) {
            Ok(text) => (text, &bytes[bytes.len()..]),
            Err(err) => {
                let valid = err.valid_up_to();
                // An invalid sequence rather than a truncated one: decode it lossily so a byte
                // of binary output can't stall the rest.
                if err.error_len().is_some() {
                    let text = String::from_utf8_lossy(bytes).into_owned();
                    partial.clear();
                    if tx.send(clean(&text)).await.is_err() {
                        break;
                    }
                    continue;
                }
                // Safety: `valid_up_to` is the length of the valid prefix.
                (
                    unsafe { std::str::from_utf8_unchecked(&bytes[..valid]) },
                    &bytes[valid..],
                )
            }
        };

        let text = clean(text);
        let rest = rest.to_vec();
        partial = rest;

        if !text.is_empty() && tx.send(text).await.is_err() {
            break;
        }
    }

    if !partial.is_empty() {
        let _ = tx.send(clean(&String::from_utf8_lossy(&partial))).await;
    }
}

/// Turns terminal output into buffer text.
///
/// Escape sequences would show up as literal junk in a buffer, and a carriage return that
/// overwrites a line in a terminal — a progress bar, say — would otherwise build one endless
/// line, so each becomes a line of its own.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.next() {
                // CSI: parameter and intermediate bytes, then one final byte.
                Some('[') => {
                    for ch in chars.by_ref() {
                        if matches!(ch, '@'..='~') {
                            break;
                        }
                    }
                }
                // OSC and the other string-terminated sequences run to BEL or ESC \.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(ch) = chars.next() {
                        match ch {
                            '\x07' => break,
                            '\x1b' if chars.peek() == Some(&'\\') => {
                                chars.next();
                                break;
                            }
                            _ => (),
                        }
                    }
                }
                // A two-byte escape, or a trailing ESC: drop it.
                Some(_) | None => (),
            },
            '\r' => {
                // Keep `\r\n` intact; the buffer's line ending handles it.
                if chars.peek() == Some(&'\n') {
                    out.push('\r');
                } else {
                    out.push('\n');
                }
            }
            _ => out.push(ch),
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn strips_escape_sequences() {
        assert_eq!(clean("plain"), "plain");
        assert_eq!(clean("\x1b[31merror\x1b[0m: bad"), "error: bad");
        assert_eq!(clean("\x1b[1;32m\x1b[Kok"), "ok");
        assert_eq!(clean("\x1b]0;title\x07done"), "done");
        assert_eq!(clean("\x1b]0;title\x1b\\done"), "done");
        assert_eq!(clean("a\x1b"), "a");
    }

    #[test]
    fn carriage_returns_become_lines() {
        assert_eq!(clean("50%\r100%\r\n"), "50%\n100%\r\n");
        assert_eq!(clean("one\ntwo\n"), "one\ntwo\n");
    }
}
