//! Pacman and sudo share a controlling PTY, including password echo settings.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

pub struct NativeTerminal {
    master: File,
    mask: Vec<bool>,
    pub child: Child,
    pub parser: vt100::Parser,
}

impl NativeTerminal {
    pub fn start(command: &mut Command, rows: u16, cols: u16) -> io::Result<Self> {
        let (mut master, mut slave) = (-1, -1);
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // openpty initializes both descriptors on success.
        if unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size,
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        let master = unsafe { File::from_raw_fd(master) };
        let slave = unsafe { File::from_raw_fd(slave) };
        for fd in [&master, &slave] {
            if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        command
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(slave)
            .env("TERM", "xterm-256color");
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        Ok(Self {
            master,
            mask: Vec::new(),
            child,
            parser: vt100::Parser::new(rows, cols, 1000),
        })
    }
    /// Read the native line discipline. Package output alone cannot open
    /// a password dialog, and the dashboard never collects a password.
    pub fn private_input(&self) -> bool {
        let mut state = std::mem::MaybeUninit::<libc::termios>::uninit();
        if unsafe { libc::tcgetattr(self.master.as_raw_fd(), state.as_mut_ptr()) } != 0 {
            return false;
        }
        let flags = unsafe { state.assume_init() }.c_lflag;
        flags & libc::ECHO == 0 && flags & libc::ICANON != 0
    }

    pub fn mask_len(&self) -> usize {
        self.mask.len()
    }

    pub fn clear_mask(&mut self) {
        self.mask.clear();
    }

    pub fn private_key(&mut self, key: KeyEvent) -> io::Result<()> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('w' | 'W') if control => {
                while self.mask.last() == Some(&true) {
                    self.mask.pop();
                }
                while self.mask.last() == Some(&false) {
                    self.mask.pop();
                }
            }
            KeyCode::Char('u' | 'U' | 'c' | 'C' | 'd' | 'D' | '\\') if control => self.clear_mask(),
            KeyCode::Backspace => {
                self.mask.pop();
            }
            KeyCode::Enter => self.clear_mask(),
            KeyCode::Char(ch) if !control && !ch.is_control() => {
                self.mask.push(matches!(ch, ' ' | '\t'))
            }
            KeyCode::Tab => self.mask.push(true),
            KeyCode::Char(_) => {}
            _ => return Ok(()),
        }
        self.input(key)
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()> {
        if self.parser.screen().size() != (rows, cols) {
            let size = libc::winsize {
                ws_row: rows,
                ws_col: cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            if unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &size) } < 0 {
                return Err(io::Error::last_os_error());
            }
            self.parser.set_size(rows, cols);
        }
        Ok(())
    }
    pub fn drain(&mut self) -> io::Result<()> {
        self.drain_with(|_| {})
    }
    /// Like `drain`, and hands over the bytes as the program printed them.
    pub fn drain_with(&mut self, mut seen: impl FnMut(&[u8])) -> io::Result<()> {
        let mut buffer = [0; 8192];
        for _ in 0..64 {
            let mut fd = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut fd, 1, 0) } <= 0 || fd.revents & libc::POLLIN == 0 {
                break;
            }
            match self.master.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    self.parser.process(&buffer[..n]);
                    seen(&buffer[..n]);
                }
                Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.master.write_all(bytes)
    }
    pub fn input(&mut self, key: KeyEvent) -> io::Result<()> {
        let s = match key.code {
            KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) && c.is_ascii() => {
                String::from(char::from(c as u8 & 31))
            }
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "\r".into(),
            KeyCode::Backspace => "\x7f".into(),
            KeyCode::Tab => "\t".into(),
            KeyCode::Esc => "\x1b".into(),
            KeyCode::Up => "\x1b[A".into(),
            KeyCode::Down => "\x1b[B".into(),
            KeyCode::Right => "\x1b[C".into(),
            KeyCode::Left => "\x1b[D".into(),
            _ => return Ok(()),
        };
        self.master.write_all(s.as_bytes())
    }
}
