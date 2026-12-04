//! Linux `struct termios` / `struct winsize` for AArch64 (asm-generic).
//!
//! Pure encoding/decoding and flag helpers; the ioctl wrappers live in
//! `termios/mod.rs`. Keeping this file `std`-free makes it host-testable
//! (`std-port/host-tests`).
//!
//! Layout (36 bytes):
//!
//! ```text
//! u32 c_iflag; u32 c_oflag; u32 c_cflag; u32 c_lflag;
//! u8  c_line;  u8 c_cc[19];
//! ```
//!
//! `struct winsize` is four `u16` (rows, cols, xpixel, ypixel = 8 bytes).

/// Size of `struct termios` in the Linux AArch64 ABI.
pub const TERMIOS_SIZE: usize = 36;
/// `NCCS`: number of control characters.
pub const NCCS: usize = 19;
/// Size of `struct winsize`.
pub const WINSIZE_SIZE: usize = 8;

// -- c_iflag ---------------------------------------------------------------
/// Ignore break condition.
pub const IGNBRK: u32 = 0o1;
/// Signal interrupt on break.
pub const BRKINT: u32 = 0o2;
/// Ignore characters with parity errors.
pub const IGNPAR: u32 = 0o4;
/// Mark parity and framing errors.
pub const PARMRK: u32 = 0o10;
/// Enable input parity checking.
pub const INPCK: u32 = 0o20;
/// Strip the eighth bit from input.
pub const ISTRIP: u32 = 0o40;
/// Map NL to CR on input.
pub const INLCR: u32 = 0o100;
/// Ignore CR on input.
pub const IGNCR: u32 = 0o200;
/// Map CR to NL on input.
pub const ICRNL: u32 = 0o400;
/// Map uppercase to lowercase on input.
pub const IUCLC: u32 = 0o1000;
/// Enable start/stop output control.
pub const IXON: u32 = 0o2000;
/// Enable any character to restart output.
pub const IXANY: u32 = 0o4000;
/// Enable start/stop input control.
pub const IXOFF: u32 = 0o10000;

// -- c_oflag ---------------------------------------------------------------
/// Enable output processing.
pub const OPOST: u32 = 0o1;
/// Map lowercase to uppercase on output.
pub const OLCUC: u32 = 0o2;
/// Map NL to CR-NL on output.
pub const ONLCR: u32 = 0o4;
/// Map CR to NL on output.
pub const OCRNL: u32 = 0o10;
/// Do not output CR at column 0.
pub const ONOCR: u32 = 0o20;
/// Do not output NL at column 0.
pub const ONLRET: u32 = 0o40;

// -- c_cflag ---------------------------------------------------------------
/// Character size mask.
pub const CSIZE: u32 = 0o60;
/// 5 bits per character.
pub const CS5: u32 = 0o0;
/// 6 bits per character.
pub const CS6: u32 = 0o20;
/// 7 bits per character.
pub const CS7: u32 = 0o40;
/// 8 bits per character.
pub const CS8: u32 = 0o60;
/// Send two stop bits.
pub const CSTOPB: u32 = 0o100;
/// Enable receiver.
pub const CREAD: u32 = 0o200;
/// Enable parity.
pub const PARENB: u32 = 0o400;
/// Odd parity.
pub const PARODD: u32 = 0o1000;
/// Hang up on last close.
pub const HUPCL: u32 = 0o2000;
/// Ignore modem control lines.
pub const CLOCAL: u32 = 0o4000;

// -- baud rates (the low bits of c_cflag) ----------------------------------
/// 9600 baud.
pub const B9600: u32 = 0o15;
/// 19200 baud.
pub const B19200: u32 = 0o16;
/// 38400 baud.
pub const B38400: u32 = 0o17;
/// 57600 baud.
pub const B57600: u32 = 0o10001;
/// 115200 baud.
pub const B115200: u32 = 0o10002;
/// Baud rate mask (`CBAUD`).
pub const CBAUD: u32 = 0o10017;

// -- c_lflag ---------------------------------------------------------------
/// Enable signals (`VINTR`, `VQUIT`, `VSUSP`).
pub const ISIG: u32 = 0o1;
/// Canonical input mode.
pub const ICANON: u32 = 0o2;
/// Echo input characters.
pub const ECHO: u32 = 0o10;
/// Echo erase as backspace-space-backspace.
pub const ECHOE: u32 = 0o20;
/// Echo `KILL` as a line of `#`.
pub const ECHOK: u32 = 0o40;
/// Echo `NL` even if `ECHO` is off.
pub const ECHONL: u32 = 0o100;
/// Disable flush after interrupt/quit/suspend.
pub const NOFLSH: u32 = 0o200;
/// Send `SIGTTOU` for background output.
pub const TOSTOP: u32 = 0o400;
/// Echo control characters as `^X`.
pub const ECHOCTL: u32 = 0o1000;
/// Erase `KILL` characters as they are typed.
pub const ECHOKE: u32 = 0o4000;
/// Enable implementation-defined input processing.
pub const IEXTEN: u32 = 0o100000;

// -- c_cc indices ----------------------------------------------------------
/// Interrupt character (`^C`).
pub const VINTR: usize = 0;
/// Quit character (`^\`).
pub const VQUIT: usize = 1;
/// Erase character (`DEL`).
pub const VERASE: usize = 2;
/// Kill-line character (`^U`).
pub const VKILL: usize = 3;
/// End-of-file character (`^D`).
pub const VEOF: usize = 4;
/// Additional end-of-line character.
pub const VEOL: usize = 5;
/// Read timeout in deciseconds (non-canonical mode).
pub const VTIME: usize = 6;
/// Minimum bytes per read (non-canonical mode).
pub const VMIN: usize = 7;
/// Switch character.
pub const VSWTC: usize = 8;
/// Start character (`^Q`).
pub const VSTART: usize = 9;
/// Stop character (`^S`).
pub const VSTOP: usize = 10;
/// Suspend character (`^Z`).
pub const VSUSP: usize = 11;
/// End-of-line character (alternate).
pub const VEOL2: usize = 12;
/// Reprint character (`^R`).
pub const VREPRINT: usize = 13;
/// Discard character (`^O`).
pub const VDISCARD: usize = 14;
/// Word-erase character (`^W`).
pub const VWERASE: usize = 15;
/// Literal-next character (`^V`).
pub const VLNEXT: usize = 16;

/// The `TCSETS` action: change immediately.
pub const TCSANOW: i32 = 0;
/// The `TCSETS` action: change after draining output.
pub const TCSADRAIN: i32 = 1;
/// The `TCSETS` action: drain output and flush input.
pub const TCSAFLUSH: i32 = 2;

/// Linux `struct termios` (AArch64).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Termios {
    /// Input flags.
    pub c_iflag: u32,
    /// Output flags.
    pub c_oflag: u32,
    /// Control flags.
    pub c_cflag: u32,
    /// Local flags.
    pub c_lflag: u32,
    /// Line discipline.
    pub c_line: u8,
    /// Control characters.
    pub c_cc: [u8; NCCS],
}

impl Termios {
    /// A sane interactive console: canonical, echo, CR->NL input, NL->CRNL
    /// output, 38400 8N1.
    pub const fn default_tty() -> Self {
        let mut c_cc = [0u8; NCCS];
        c_cc[VINTR] = 3; // ^C
        c_cc[VQUIT] = 28; // ^\
        c_cc[VERASE] = 127; // DEL
        c_cc[VKILL] = 21; // ^U
        c_cc[VEOF] = 4; // ^D
        c_cc[VEOL] = 0;
        c_cc[VTIME] = 0;
        c_cc[VMIN] = 1;
        c_cc[VSTART] = 17; // ^Q
        c_cc[VSTOP] = 19; // ^S
        c_cc[VSUSP] = 26; // ^Z
        c_cc[VREPRINT] = 18; // ^R
        c_cc[VDISCARD] = 15; // ^O
        c_cc[VWERASE] = 23; // ^W
        c_cc[VLNEXT] = 22; // ^V
        Self {
            c_iflag: ICRNL | IXON,
            c_oflag: OPOST | ONLCR,
            c_cflag: CREAD | CS8 | B38400,
            c_lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHONL | ECHOCTL | ECHOKE | IEXTEN,
            c_line: 0,
            c_cc,
        }
    }

    /// Is canonical (line-buffered) input enabled?
    pub const fn is_canonical(&self) -> bool {
        self.c_lflag & ICANON != 0
    }

    /// Is input echoed by the terminal?
    pub const fn echo_enabled(&self) -> bool {
        self.c_lflag & ECHO != 0
    }

    /// Are signal characters (`^C`, `^\`, `^Z`) enabled?
    pub const fn signals_enabled(&self) -> bool {
        self.c_lflag & ISIG != 0
    }

    /// Turn echo on or off.
    pub fn set_echo(&mut self, on: bool) {
        if on {
            self.c_lflag |= ECHO | ECHOE | ECHOK;
        } else {
            self.c_lflag &= !ECHO;
        }
    }

    /// Turn canonical mode on or off.
    pub fn set_canonical(&mut self, on: bool) {
        if on {
            self.c_lflag |= ICANON;
        } else {
            self.c_lflag &= !ICANON;
        }
    }

    /// Serialise into the 36-byte ABI structure.
    pub fn to_bytes(self) -> [u8; TERMIOS_SIZE] {
        let mut out = [0u8; TERMIOS_SIZE];
        out[0..4].copy_from_slice(&self.c_iflag.to_le_bytes());
        out[4..8].copy_from_slice(&self.c_oflag.to_le_bytes());
        out[8..12].copy_from_slice(&self.c_cflag.to_le_bytes());
        out[12..16].copy_from_slice(&self.c_lflag.to_le_bytes());
        out[16] = self.c_line;
        out[17..17 + NCCS].copy_from_slice(&self.c_cc);
        out
    }

    /// Parse the 36-byte ABI structure.
    pub fn from_bytes(raw: &[u8; TERMIOS_SIZE]) -> Self {
        let mut c_cc = [0u8; NCCS];
        c_cc.copy_from_slice(&raw[17..17 + NCCS]);
        Self {
            c_iflag: u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
            c_oflag: u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
            c_cflag: u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]),
            c_lflag: u32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]),
            c_line: raw[16],
            c_cc,
        }
    }
}

/// Linux `struct winsize`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinSize {
    /// Rows (height) in characters.
    pub rows: u16,
    /// Columns (width) in characters.
    pub cols: u16,
    /// Width in pixels (0 when unknown).
    pub xpixel: u16,
    /// Height in pixels (0 when unknown).
    pub ypixel: u16,
}

impl WinSize {
    /// The 80x24 fallback used when the kernel has no window size.
    pub const DEFAULT: WinSize = WinSize {
        rows: 24,
        cols: 80,
        xpixel: 0,
        ypixel: 0,
    };

    /// Build a character-cell size.
    pub const fn new(rows: u16, cols: u16) -> Self {
        Self {
            rows,
            cols,
            xpixel: 0,
            ypixel: 0,
        }
    }

    /// A size is usable when it has at least one row and one column.
    pub const fn is_valid(self) -> bool {
        self.rows != 0 && self.cols != 0
    }

    /// Return `self` when valid, otherwise [`WinSize::DEFAULT`].
    pub const fn or_default(self) -> Self {
        if self.is_valid() {
            self
        } else {
            Self::DEFAULT
        }
    }

    /// Serialise into the 8-byte ABI structure.
    pub fn to_bytes(self) -> [u8; WINSIZE_SIZE] {
        let mut out = [0u8; WINSIZE_SIZE];
        out[0..2].copy_from_slice(&self.rows.to_le_bytes());
        out[2..4].copy_from_slice(&self.cols.to_le_bytes());
        out[4..6].copy_from_slice(&self.xpixel.to_le_bytes());
        out[6..8].copy_from_slice(&self.ypixel.to_le_bytes());
        out
    }

    /// Parse the 8-byte ABI structure.
    pub fn from_bytes(raw: &[u8; WINSIZE_SIZE]) -> Self {
        Self {
            rows: u16::from_le_bytes([raw[0], raw[1]]),
            cols: u16::from_le_bytes([raw[2], raw[3]]),
            xpixel: u16::from_le_bytes([raw[4], raw[5]]),
            ypixel: u16::from_le_bytes([raw[6], raw[7]]),
        }
    }
}

impl Default for WinSize {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn termios_layout_is_36_bytes() {
        assert_eq!(TERMIOS_SIZE, 36);
        assert_eq!(17 + NCCS, TERMIOS_SIZE);
        let raw = Termios::default_tty().to_bytes();
        assert_eq!(raw.len(), 36);
        assert_eq!(&raw[17..18], &[3]); // VINTR
        assert_eq!(raw[16], 0); // c_line
    }

    #[test]
    fn termios_roundtrip() {
        let mut t = Termios::default_tty();
        t.set_echo(false);
        t.set_canonical(false);
        t.c_cc[VMIN] = 0;
        t.c_cc[VTIME] = 10;
        let parsed = Termios::from_bytes(&t.to_bytes());
        assert_eq!(parsed, t);
        assert!(!parsed.echo_enabled());
        assert!(!parsed.is_canonical());
        assert!(parsed.signals_enabled());
    }

    #[test]
    fn echo_and_canonical_flags() {
        let mut t = Termios::default_tty();
        assert!(t.echo_enabled() && t.is_canonical() && t.signals_enabled());
        t.set_echo(false);
        assert!(!t.echo_enabled());
        assert_eq!(t.c_lflag & ICANON, ICANON);
        t.set_echo(true);
        assert_ne!(t.c_lflag & ECHO, 0);
        t.set_canonical(false);
        assert_eq!(t.c_lflag & ICANON, 0); // only ICANON cleared
        assert_ne!(t.c_lflag & ECHO, 0); // echo stays enabled
    }

    #[test]
    fn default_flags_match_the_kernel_tty() {
        // Keep in sync with crates/vfs/src/tty.rs.
        let t = Termios::default_tty();
        assert_eq!(t.c_iflag, ICRNL | IXON);
        assert_eq!(t.c_oflag, OPOST | ONLCR);
        assert_eq!(t.c_cflag, CREAD | CS8 | B38400);
        assert_ne!(t.c_lflag & (ISIG | ICANON | ECHO), 0);
    }

    #[test]
    fn winsize_layout_and_fallback() {
        assert_eq!(WINSIZE_SIZE, 8);
        let ws = WinSize { rows: 24, cols: 80, xpixel: 640, ypixel: 480 };
        assert_eq!(WinSize::from_bytes(&ws.to_bytes()), ws);
        assert_eq!(&ws.to_bytes()[0..4], &[24, 0, 80, 0]);
        assert_eq!(WinSize::DEFAULT.rows, 24);
        assert_eq!(WinSize::DEFAULT.cols, 80);
        assert_eq!(WinSize::new(0, 0).or_default(), WinSize::DEFAULT);
        assert_eq!(WinSize::new(40, 100).or_default(), WinSize::new(40, 100));
    }
}
