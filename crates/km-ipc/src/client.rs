//! App side of the control channel: spawn a helper and talk to it.

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, poll};

use crate::shm::LAYOUT;
use crate::wire::{Message, Notice, PROTOCOL, Reply, Request, read_frame, send_fd, write_frame};

/// One running helper process.  Dropping it kills the helper.
pub struct HelperClient {
    child: Child,
    socket: UnixStream,
    seq: u32,
    /// Notices that arrived while waiting for a reply, oldest first.
    pub notices: VecDeque<Notice>,
}

impl HelperClient {
    /// Start `exe run` with one end of a socket pair as its stdin, and check
    /// that both sides speak the same protocol and memory layout.
    pub fn spawn(exe: &Path) -> io::Result<HelperClient> {
        let (ours, theirs) = UnixStream::pair()?;
        let child = Command::new(exe)
            .arg("run")
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .spawn()?;
        let mut client = HelperClient {
            child,
            socket: ours,
            seq: 0,
            notices: VecDeque::new(),
        };
        let hello = Request::Hello {
            protocol: PROTOCOL,
            layout: LAYOUT,
        };
        match client.request(hello, &[])? {
            (Reply::Ok, _) => Ok(client),
            (other, _) => Err(io::Error::other(format!("helper refused hello: {other:?}"))),
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Limit how long a request waits for each read and write; `None`
    /// waits forever.  A helper that hangs then fails the request instead
    /// of the caller.  After a timeout the channel may hold half a frame:
    /// treat the helper as lost.
    pub fn set_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.socket.set_read_timeout(timeout)?;
        self.socket.set_write_timeout(timeout)
    }

    /// Collect the notices the helper sent since the last request, without
    /// waiting for more.
    pub fn poll_notices(&mut self) -> io::Result<()> {
        loop {
            let mut fds = [PollFd::new(&self.socket, PollFlags::IN)];
            if poll(&mut fds, Some(&rustix::event::Timespec::default()))? == 0 {
                return Ok(());
            }
            if fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR)
                && !fds[0].revents().contains(PollFlags::IN)
            {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            // The helper writes whole frames, so a readable socket holds
            // one.  Anything but a notice is a late reply: dropped.
            if let (Message::Notice { body }, _) = read_frame(&mut self.socket)? {
                self.notices.push_back(body);
            }
        }
    }

    /// Kill the helper now.
    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Send a request and wait for its reply.  `Reply::Err` becomes an error.
    pub fn request(&mut self, body: Request, blob: &[u8]) -> io::Result<(Reply, Vec<u8>)> {
        self.request_with_params_after_load(body, blob, false)
    }

    /// Ask for the post-load parameters in a successful replacement's reply.
    pub fn request_with_params_after_load(
        &mut self,
        body: Request,
        blob: &[u8],
        params_after_load: bool,
    ) -> io::Result<(Reply, Vec<u8>)> {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let msg = Message::Request {
            seq,
            body,
            params_after_load,
        };
        write_frame(&mut self.socket, &msg, blob)?;
        self.reply(seq)
    }

    /// `Activate`, followed by the chain's memfd the helper must map.
    pub fn activate(
        &mut self,
        sample_rate: u32,
        max_frames: u32,
        stage: u8,
        cpu: Option<u16>,
        chain_fd: BorrowedFd<'_>,
    ) -> io::Result<Reply> {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let body = Request::Activate {
            sample_rate,
            max_frames,
            stage,
            cpu,
        };
        let msg = Message::Request {
            seq,
            body,
            params_after_load: false,
        };
        write_frame(&mut self.socket, &msg, &[])?;
        send_fd(self.socket.as_fd(), chain_fd)?;
        Ok(self.reply(seq)?.0)
    }

    fn reply(&mut self, seq: u32) -> io::Result<(Reply, Vec<u8>)> {
        loop {
            match read_frame(&mut self.socket)? {
                (Message::Reply { seq: got, body }, blob) if got == seq => {
                    return match body {
                        Reply::Err { message } => Err(io::Error::other(message)),
                        body => Ok((body, blob)),
                    };
                }
                (Message::Notice { body }, _) => self.notices.push_back(body),
                // A reply to an older request or a stray request: ignore.
                _ => {}
            }
        }
    }

    /// Whether the helper process has exited (non-blocking).
    pub fn exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)) | Err(_))
    }
}

impl Drop for HelperClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
