use std::collections::VecDeque;
use std::ffi::CString;
use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

fn monotonic_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

const MAX_SCROLLBACK: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgb {
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

impl Rgb {
    #[must_use]
    pub const fn from_u8(r: u8, g: u8, b: u8) -> Self {
        Self {
            r: r as f32 / 255.0,
            g: g as f32 / 255.0,
            b: b as f32 / 255.0,
        }
    }
}

pub const DEFAULT_FG: Rgb = Rgb::from_u8(233, 232, 223); // #E9E8DF
pub const DEFAULT_BG: Rgb = Rgb::from_u8(24, 29, 32); // #181D20

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TermStyle {
    pub fg: Rgb,
    pub bg: Option<Rgb>,
    pub bold: bool,
    pub dim: bool,
    pub inverse: bool,
}

impl Default for TermStyle {
    fn default() -> Self {
        Self {
            fg: DEFAULT_FG,
            bg: None,
            bold: false,
            dim: false,
            inverse: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TermCell {
    pub ch: char,
    pub style: TermStyle,
}

impl Default for TermCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            style: TermStyle::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    Ground,
    Escape,
    Csi,
    Osc,
    OscEsc,
    Charset,
}

#[derive(Debug)]
pub struct VtGrid {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<TermCell>,
    alt_cells: Vec<TermCell>,
    pub in_alt_screen: bool,
    pub scrollback: VecDeque<Vec<TermCell>>,
    pub scroll_offset: usize,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub cursor_visible: bool,
    pub app_cursor_keys: bool,
    pub bracketed_paste: bool,
    pub exited: Option<i32>,
    style: TermStyle,
    saved_cursor: (usize, usize, TermStyle),
    alt_saved_cursor: (usize, usize, TermStyle),
    scroll_top: usize,
    scroll_bottom: usize,
    wrap_pending: bool,
    parse_state: ParseState,
    csi_buf: Vec<u8>,
    utf8_buf: Vec<u8>,
    pending_replies: Vec<Vec<u8>>,
}

impl VtGrid {
    #[must_use]
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(10);
        let rows = rows.max(4);
        Self {
            cols,
            rows,
            cells: vec![TermCell::default(); cols * rows],
            alt_cells: vec![TermCell::default(); cols * rows],
            in_alt_screen: false,
            scrollback: VecDeque::with_capacity(MAX_SCROLLBACK),
            scroll_offset: 0,
            cursor_row: 0,
            cursor_col: 0,
            cursor_visible: true,
            app_cursor_keys: false,
            bracketed_paste: false,
            exited: None,
            style: TermStyle::default(),
            saved_cursor: (0, 0, TermStyle::default()),
            alt_saved_cursor: (0, 0, TermStyle::default()),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            wrap_pending: false,
            parse_state: ParseState::Ground,
            csi_buf: Vec::with_capacity(64),
            utf8_buf: Vec::with_capacity(4),
            pending_replies: Vec::new(),
        }
    }

    pub fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.max(10);
        let new_rows = new_rows.max(4);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }
        self.cells = resize_buffer(&self.cells, self.cols, self.rows, new_cols, new_rows);
        self.alt_cells = resize_buffer(&self.alt_cells, self.cols, self.rows, new_cols, new_rows);
        self.cols = new_cols;
        self.rows = new_rows;
        self.cursor_row = self.cursor_row.min(new_rows - 1);
        self.cursor_col = self.cursor_col.min(new_cols - 1);
        self.scroll_top = 0;
        self.scroll_bottom = new_rows - 1;
        self.wrap_pending = false;
    }

    pub fn scroll_view(&mut self, delta_lines: isize) {
        if self.in_alt_screen {
            self.scroll_offset = 0;
            return;
        }
        let max_off = self.scrollback.len();
        if delta_lines > 0 {
            self.scroll_offset = (self.scroll_offset + delta_lines as usize).min(max_off);
        } else {
            self.scroll_offset = self.scroll_offset.saturating_sub((-delta_lines) as usize);
        }
    }

    pub fn take_replies(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.pending_replies)
    }

    #[must_use]
    pub fn visible_row(&self, row: usize) -> &[TermCell] {
        let active = self.active_cells();
        if !self.in_alt_screen && self.scroll_offset > 0 {
            let total_hist = self.scrollback.len();
            let virtual_idx = total_hist.saturating_sub(self.scroll_offset) + row;
            if virtual_idx < total_hist {
                return &self.scrollback[virtual_idx];
            }
            let live_row = virtual_idx - total_hist;
            let start = live_row.min(self.rows - 1) * self.cols;
            return &active[start..start + self.cols];
        }
        let start = row.min(self.rows - 1) * self.cols;
        &active[start..start + self.cols]
    }

    #[must_use]
    pub fn snapshot_text(&self, max_lines: usize) -> String {
        let start_row = self.rows.saturating_sub(max_lines);
        let mut lines = Vec::new();
        for r in start_row..self.rows {
            let row = self.visible_row(r);
            let s: String = row.iter().map(|c| c.ch).collect();
            lines.push(s.trim_end().to_string());
        }
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines.join("\n")
    }

    /// Dumps scrollback (when primary screen) plus active screen rows, returning the last `tail_lines`.
    #[must_use]
    pub fn dump_history_and_screen(&self, tail_lines: usize) -> String {
        let mut all = Vec::new();
        if !self.in_alt_screen {
            for sb in &self.scrollback {
                let s: String = sb.iter().map(|c| c.ch).collect();
                all.push(s.trim_end().to_string());
            }
        }
        let active = self.active_cells();
        for r in 0..self.rows {
            let start = r * self.cols;
            let row = &active[start..start + self.cols];
            let s: String = row.iter().map(|c| c.ch).collect();
            all.push(s.trim_end().to_string());
        }
        while all.last().is_some_and(String::is_empty) {
            all.pop();
        }
        if tail_lines > 0 && all.len() > tail_lines {
            let drop_count = all.len() - tail_lines;
            all.drain(..drop_count);
        }
        all.join("\n")
    }

    fn active_cells(&self) -> &[TermCell] {
        if self.in_alt_screen {
            &self.alt_cells
        } else {
            &self.cells
        }
    }

    fn active_cells_mut(&mut self) -> &mut Vec<TermCell> {
        if self.in_alt_screen {
            &mut self.alt_cells
        } else {
            &mut self.cells
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match self.parse_state {
                ParseState::Ground => self.handle_ground_byte(b),
                ParseState::Escape => self.handle_escape_byte(b),
                ParseState::Csi => self.handle_csi_byte(b),
                ParseState::Osc => {
                    if b == 0x07 {
                        self.parse_state = ParseState::Ground;
                    } else if b == 0x1b {
                        self.parse_state = ParseState::OscEsc;
                    }
                }
                ParseState::OscEsc => {
                    if b == b'\\' {
                        self.parse_state = ParseState::Ground;
                    } else if b != 0x1b {
                        self.parse_state = ParseState::Osc;
                    }
                }
                ParseState::Charset => {
                    self.parse_state = ParseState::Ground;
                }
            }
        }
    }

    fn handle_ground_byte(&mut self, b: u8) {
        if !self.utf8_buf.is_empty() {
            if (b & 0b1100_0000) == 0b1000_0000 {
                self.utf8_buf.push(b);
                if let Ok(s) = std::str::from_utf8(&self.utf8_buf) {
                    let ch = s.chars().next().unwrap_or('\u{FFFD}');
                    self.utf8_buf.clear();
                    self.put_char(ch);
                } else if self.utf8_buf.len() >= 4 {
                    self.utf8_buf.clear();
                    self.put_char('\u{FFFD}');
                }
                return;
            }
            self.utf8_buf.clear();
        }

        match b {
            0x1b => self.parse_state = ParseState::Escape,
            b'\r' => {
                self.cursor_col = 0;
                self.wrap_pending = false;
            }
            b'\n' | 0x0b | 0x0c => {
                self.line_feed();
                self.wrap_pending = false;
            }
            0x08 => {
                self.cursor_col = self.cursor_col.saturating_sub(1);
                self.wrap_pending = false;
            }
            b'\t' => {
                let next_tab = ((self.cursor_col / 8) + 1) * 8;
                self.cursor_col = next_tab.min(self.cols - 1);
                self.wrap_pending = false;
            }
            0x00..=0x1f | 0x7f => {}
            0x20..=0x7e => self.put_char(b as char),
            0x80..=0xff => {
                self.utf8_buf.push(b);
            }
        }
    }

    fn handle_escape_byte(&mut self, b: u8) {
        match b {
            b'[' => {
                self.csi_buf.clear();
                self.parse_state = ParseState::Csi;
            }
            b']' => {
                self.parse_state = ParseState::Osc;
            }
            b'(' | b')' | b'*' | b'+' => {
                self.parse_state = ParseState::Charset;
            }
            b'7' => {
                self.save_cursor();
                self.parse_state = ParseState::Ground;
            }
            b'8' => {
                self.restore_cursor();
                self.parse_state = ParseState::Ground;
            }
            b'M' => {
                // Reverse index
                if self.cursor_row == self.scroll_top {
                    self.scroll_down(self.scroll_top, self.scroll_bottom, 1);
                } else {
                    self.cursor_row = self.cursor_row.saturating_sub(1);
                }
                self.wrap_pending = false;
                self.parse_state = ParseState::Ground;
            }
            b'D' => {
                self.line_feed();
                self.parse_state = ParseState::Ground;
            }
            b'E' => {
                self.cursor_col = 0;
                self.line_feed();
                self.parse_state = ParseState::Ground;
            }
            b'c' => {
                // Full reset
                let (c, r) = (self.cols, self.rows);
                *self = Self::new(c, r);
            }
            _ => {
                self.parse_state = ParseState::Ground;
            }
        }
    }

    fn handle_csi_byte(&mut self, b: u8) {
        if (0x40..=0x7e).contains(&b) {
            let seq = std::mem::take(&mut self.csi_buf);
            self.dispatch_csi(&seq, b);
            self.parse_state = ParseState::Ground;
        } else if self.csi_buf.len() < 128 {
            self.csi_buf.push(b);
        } else {
            self.csi_buf.clear();
            self.parse_state = ParseState::Ground;
        }
    }

    fn dispatch_csi(&mut self, raw: &[u8], final_byte: u8) {
        let s = String::from_utf8_lossy(raw);
        let private = s.starts_with('?');
        let cleaned = s.trim_start_matches(['?', '>', '!', '=']);
        let params: Vec<usize> = if cleaned.is_empty() {
            Vec::new()
        } else {
            cleaned
                .split(';')
                .map(|part| part.parse::<usize>().unwrap_or(0))
                .collect()
        };
        let p = |idx: usize, default: usize| -> usize {
            params
                .get(idx)
                .copied()
                .filter(|&v| v > 0)
                .unwrap_or(default)
        };
        let p_zero = |idx: usize| -> usize { params.get(idx).copied().unwrap_or(0) };

        if private {
            match final_byte {
                b'h' | b'l' => {
                    let enable = final_byte == b'h';
                    for &mode in &params {
                        match mode {
                            1 => self.app_cursor_keys = enable,
                            25 => self.cursor_visible = enable,
                            47 | 1047 | 1049 => self.set_alt_screen(enable, mode == 1049),
                            2004 => self.bracketed_paste = enable,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        match final_byte {
            b'A' => {
                self.cursor_row = self.cursor_row.saturating_sub(p(0, 1));
                self.wrap_pending = false;
            }
            b'B' | b'e' => {
                self.cursor_row = (self.cursor_row + p(0, 1)).min(self.rows - 1);
                self.wrap_pending = false;
            }
            b'C' | b'a' => {
                self.cursor_col = (self.cursor_col + p(0, 1)).min(self.cols - 1);
                self.wrap_pending = false;
            }
            b'D' => {
                self.cursor_col = self.cursor_col.saturating_sub(p(0, 1));
                self.wrap_pending = false;
            }
            b'E' => {
                self.cursor_row = (self.cursor_row + p(0, 1)).min(self.rows - 1);
                self.cursor_col = 0;
                self.wrap_pending = false;
            }
            b'F' => {
                self.cursor_row = self.cursor_row.saturating_sub(p(0, 1));
                self.cursor_col = 0;
                self.wrap_pending = false;
            }
            b'G' | b'`' => {
                self.cursor_col = (p(0, 1) - 1).min(self.cols - 1);
                self.wrap_pending = false;
            }
            b'd' => {
                self.cursor_row = (p(0, 1) - 1).min(self.rows - 1);
                self.wrap_pending = false;
            }
            b'H' | b'f' => {
                let row = p(0, 1) - 1;
                let col = p(1, 1) - 1;
                self.cursor_row = row.min(self.rows - 1);
                self.cursor_col = col.min(self.cols - 1);
                self.wrap_pending = false;
            }
            b'J' => {
                let mode = p_zero(0);
                self.erase_display(mode);
            }
            b'K' => {
                let mode = p_zero(0);
                self.erase_line(mode);
            }
            b'L' => {
                let n = p(0, 1);
                if self.cursor_row >= self.scroll_top && self.cursor_row <= self.scroll_bottom {
                    self.scroll_down(self.cursor_row, self.scroll_bottom, n);
                }
            }
            b'M' => {
                let n = p(0, 1);
                if self.cursor_row >= self.scroll_top && self.cursor_row <= self.scroll_bottom {
                    self.scroll_up(self.cursor_row, self.scroll_bottom, n, false);
                }
            }
            b'P' => {
                let n = p(0, 1);
                self.delete_chars(n);
            }
            b'@' => {
                let n = p(0, 1);
                self.insert_chars(n);
            }
            b'X' => {
                let n = p(0, 1);
                self.erase_chars(n);
            }
            b'S' => {
                let n = p(0, 1);
                self.scroll_up(self.scroll_top, self.scroll_bottom, n, !self.in_alt_screen);
            }
            b'T' => {
                let n = p(0, 1);
                self.scroll_down(self.scroll_top, self.scroll_bottom, n);
            }
            b'r' => {
                let top = p(0, 1).saturating_sub(1).min(self.rows - 1);
                let bot = p(1, self.rows).saturating_sub(1).min(self.rows - 1);
                if top < bot {
                    self.scroll_top = top;
                    self.scroll_bottom = bot;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                }
                self.cursor_row = 0;
                self.cursor_col = 0;
                self.wrap_pending = false;
            }
            b's' => self.save_cursor(),
            b'u' => self.restore_cursor(),
            b'm' => self.apply_sgr(&params),
            b'n' => {
                if p_zero(0) == 6 {
                    let reply = format!("\x1b[{};{}R", self.cursor_row + 1, self.cursor_col + 1);
                    self.pending_replies.push(reply.into_bytes());
                } else if p_zero(0) == 5 {
                    self.pending_replies.push(b"\x1b[0n".to_vec());
                }
            }
            b'c' if !s.starts_with('>') => {
                self.pending_replies.push(b"\x1b[?1;2c".to_vec());
            }
            _ => {}
        }
    }

    fn save_cursor(&mut self) {
        let val = (self.cursor_row, self.cursor_col, self.style);
        if self.in_alt_screen {
            self.alt_saved_cursor = val;
        } else {
            self.saved_cursor = val;
        }
    }

    fn restore_cursor(&mut self) {
        let (r, c, st) = if self.in_alt_screen {
            self.alt_saved_cursor
        } else {
            self.saved_cursor
        };
        self.cursor_row = r.min(self.rows - 1);
        self.cursor_col = c.min(self.cols - 1);
        self.style = st;
        self.wrap_pending = false;
    }

    fn set_alt_screen(&mut self, enable: bool, save_and_clear: bool) {
        if enable == self.in_alt_screen {
            return;
        }
        if enable {
            if save_and_clear {
                self.saved_cursor = (self.cursor_row, self.cursor_col, self.style);
            }
            self.in_alt_screen = true;
            self.scroll_offset = 0;
            if save_and_clear {
                self.alt_cells.fill(TermCell::default());
                self.cursor_row = 0;
                self.cursor_col = 0;
            }
        } else {
            self.in_alt_screen = false;
            if save_and_clear {
                self.restore_cursor();
            }
        }
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.wrap_pending = false;
    }

    fn put_char(&mut self, ch: char) {
        if self.wrap_pending {
            self.cursor_col = 0;
            self.line_feed();
            self.wrap_pending = false;
        }
        let idx = self.cursor_row * self.cols + self.cursor_col;
        let cell = TermCell {
            ch,
            style: self.style,
        };
        let cells = self.active_cells_mut();
        if idx < cells.len() {
            cells[idx] = cell;
        }
        if self.cursor_col + 1 >= self.cols {
            self.wrap_pending = true;
        } else {
            self.cursor_col += 1;
        }
        self.scroll_offset = 0;
    }

    fn line_feed(&mut self) {
        if self.cursor_row == self.scroll_bottom {
            let record_sb = !self.in_alt_screen && self.scroll_top == 0;
            self.scroll_up(self.scroll_top, self.scroll_bottom, 1, record_sb);
        } else if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
        }
        self.scroll_offset = 0;
    }

    fn scroll_up(&mut self, top: usize, bottom: usize, n: usize, record_scrollback: bool) {
        let top = top.min(self.rows - 1);
        let bottom = bottom.min(self.rows - 1);
        if top > bottom {
            return;
        }
        let span = bottom - top + 1;
        let count = n.min(span);
        let cols = self.cols;
        let blank = TermCell {
            ch: ' ',
            style: TermStyle {
                bg: self.style.bg,
                ..TermStyle::default()
            },
        };

        if record_scrollback {
            for r in 0..count {
                let start = (top + r) * cols;
                let line = self.cells[start..start + cols].to_vec();
                if self.scrollback.len() >= MAX_SCROLLBACK {
                    self.scrollback.pop_front();
                }
                self.scrollback.push_back(line);
            }
        }

        let cells = self.active_cells_mut();
        for r in top..=bottom - count {
            let dst = r * cols;
            let src = (r + count) * cols;
            cells.copy_within(src..src + cols, dst);
        }
        for r in (bottom + 1 - count)..=bottom {
            let start = r * cols;
            cells[start..start + cols].fill(blank);
        }
    }

    fn scroll_down(&mut self, top: usize, bottom: usize, n: usize) {
        let top = top.min(self.rows - 1);
        let bottom = bottom.min(self.rows - 1);
        if top > bottom {
            return;
        }
        let span = bottom - top + 1;
        let count = n.min(span);
        let cols = self.cols;
        let blank = TermCell::default();
        let cells = self.active_cells_mut();
        for r in (top + count..=bottom).rev() {
            let dst = r * cols;
            let src = (r - count) * cols;
            cells.copy_within(src..src + cols, dst);
        }
        for r in top..top + count {
            let start = r * cols;
            cells[start..start + cols].fill(blank);
        }
    }

    fn erase_display(&mut self, mode: usize) {
        let cols = self.cols;
        let rows = self.rows;
        let cr = self.cursor_row;
        let cc = self.cursor_col;
        let blank = TermCell {
            ch: ' ',
            style: TermStyle {
                bg: self.style.bg,
                ..TermStyle::default()
            },
        };
        let cells = self.active_cells_mut();
        match mode {
            0 => {
                let start = cr * cols + cc;
                cells[start..rows * cols].fill(blank);
            }
            1 => {
                let end = (cr * cols + cc + 1).min(rows * cols);
                cells[0..end].fill(blank);
            }
            2 | 3 => {
                cells.fill(blank);
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, mode: usize) {
        let cols = self.cols;
        let row_start = self.cursor_row * cols;
        let row_end = row_start + cols;
        let cur = row_start + self.cursor_col;
        let blank = TermCell {
            ch: ' ',
            style: TermStyle {
                bg: self.style.bg,
                ..TermStyle::default()
            },
        };
        let cells = self.active_cells_mut();
        match mode {
            0 => cells[cur..row_end].fill(blank),
            1 => cells[row_start..(cur + 1).min(row_end)].fill(blank),
            2 => cells[row_start..row_end].fill(blank),
            _ => {}
        }
    }

    fn erase_chars(&mut self, n: usize) {
        let row_start = self.cursor_row * self.cols;
        let start = row_start + self.cursor_col;
        let end = (start + n).min(row_start + self.cols);
        self.active_cells_mut()[start..end].fill(TermCell::default());
    }

    fn delete_chars(&mut self, n: usize) {
        let cols = self.cols;
        let row_start = self.cursor_row * cols;
        let col = self.cursor_col;
        let n = n.min(cols - col);
        let cells = self.active_cells_mut();
        cells.copy_within(row_start + col + n..row_start + cols, row_start + col);
        cells[row_start + cols - n..row_start + cols].fill(TermCell::default());
    }

    fn insert_chars(&mut self, n: usize) {
        let cols = self.cols;
        let row_start = self.cursor_row * cols;
        let col = self.cursor_col;
        let n = n.min(cols - col);
        let cells = self.active_cells_mut();
        cells.copy_within(row_start + col..row_start + cols - n, row_start + col + n);
        cells[row_start + col..row_start + col + n].fill(TermCell::default());
    }

    fn apply_sgr(&mut self, params: &[usize]) {
        if params.is_empty() {
            self.style = TermStyle::default();
            return;
        }
        let mut i = 0;
        while i < params.len() {
            match params[i] {
                0 => self.style = TermStyle::default(),
                1 => self.style.bold = true,
                2 => self.style.dim = true,
                7 => self.style.inverse = true,
                22 => {
                    self.style.bold = false;
                    self.style.dim = false;
                }
                27 => self.style.inverse = false,
                30..=37 => self.style.fg = ansi_16(params[i] - 30, false),
                39 => self.style.fg = DEFAULT_FG,
                40..=47 => self.style.bg = Some(ansi_16(params[i] - 40, false)),
                49 => self.style.bg = None,
                90..=97 => self.style.fg = ansi_16(params[i] - 90, true),
                100..=107 => self.style.bg = Some(ansi_16(params[i] - 100, true)),
                38 | 48 => {
                    let is_fg = params[i] == 38;
                    if i + 2 < params.len() && params[i + 1] == 5 {
                        let color = xterm_256(params[i + 2]);
                        if is_fg {
                            self.style.fg = color;
                        } else {
                            self.style.bg = Some(color);
                        }
                        i += 2;
                    } else if i + 4 < params.len() && params[i + 1] == 2 {
                        let color = Rgb::from_u8(
                            params[i + 2].min(255) as u8,
                            params[i + 3].min(255) as u8,
                            params[i + 4].min(255) as u8,
                        );
                        if is_fg {
                            self.style.fg = color;
                        } else {
                            self.style.bg = Some(color);
                        }
                        i += 4;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

fn resize_buffer(
    old: &[TermCell],
    old_cols: usize,
    old_rows: usize,
    new_cols: usize,
    new_rows: usize,
) -> Vec<TermCell> {
    let mut next = vec![TermCell::default(); new_cols * new_rows];
    let copy_rows = old_rows.min(new_rows);
    let copy_cols = old_cols.min(new_cols);
    for r in 0..copy_rows {
        let src = r * old_cols;
        let dst = r * new_cols;
        next[dst..dst + copy_cols].copy_from_slice(&old[src..src + copy_cols]);
    }
    next
}

#[must_use]
fn ansi_16(idx: usize, bright: bool) -> Rgb {
    match (idx, bright) {
        (0, false) => Rgb::from_u8(21, 22, 30),
        (1, false) => Rgb::from_u8(224, 108, 117),
        (2, false) => Rgb::from_u8(158, 206, 106),
        (3, false) => Rgb::from_u8(224, 175, 104),
        (4, false) => Rgb::from_u8(122, 162, 247),
        (5, false) => Rgb::from_u8(187, 154, 247),
        (6, false) => Rgb::from_u8(125, 207, 255),
        (7, false) => Rgb::from_u8(178, 185, 184),
        (0, true) => Rgb::from_u8(92, 99, 112),
        (1, true) => Rgb::from_u8(242, 131, 107),
        (2, true) => Rgb::from_u8(172, 219, 122),
        (3, true) => Rgb::from_u8(235, 198, 128),
        (4, true) => Rgb::from_u8(137, 180, 250),
        (5, true) => Rgb::from_u8(203, 166, 247),
        (6, true) => Rgb::from_u8(148, 226, 213),
        (7, true) => Rgb::from_u8(233, 232, 223),
        _ => DEFAULT_FG,
    }
}

#[must_use]
fn xterm_256(n: usize) -> Rgb {
    if n < 16 {
        return ansi_16(n % 8, n >= 8);
    }
    if (16..=231).contains(&n) {
        let v = n - 16;
        let r = v / 36;
        let g = (v % 36) / 6;
        let b = v % 6;
        let map = |c: usize| if c == 0 { 0 } else { (55 + c * 40) as u8 };
        return Rgb::from_u8(map(r), map(g), map(b));
    }
    if (232..=255).contains(&n) {
        let gray = (8 + (n - 232) * 10) as u8;
        return Rgb::from_u8(gray, gray, gray);
    }
    DEFAULT_FG
}

#[derive(Debug, Clone, Default)]
pub struct PtyLaunchConfig {
    pub cwd: Option<String>,
    pub rcfile_path: Option<String>,
    pub env_vars: Vec<(String, String)>,
}

pub struct PtyTerminal {
    master_fd: RawFd,
    child_pid: libc::pid_t,
    pub grid: Arc<Mutex<VtGrid>>,
    dirty: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    last_output_ms: Arc<AtomicU64>,
    reader_thread: Option<std::thread::JoinHandle<()>>,
}

impl PtyTerminal {
    pub fn spawn_shell<F>(
        cols: usize,
        rows: usize,
        cwd: Option<&str>,
        on_dirty: F,
    ) -> io::Result<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        Self::spawn_shell_with_config(
            cols,
            rows,
            PtyLaunchConfig {
                cwd: cwd.map(ToString::to_string),
                rcfile_path: None,
                env_vars: Vec::new(),
            },
            on_dirty,
        )
    }

    pub fn spawn_shell_with_config<F>(
        cols: usize,
        rows: usize,
        config: PtyLaunchConfig,
        on_dirty: F,
    ) -> io::Result<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        // Pre-allocate CStrings before fork so the child uses only async-signal-safe calls.
        let c_cwd = config.cwd.as_deref().and_then(|s| CString::new(s).ok());
        let c_rcfile = config
            .rcfile_path
            .as_deref()
            .and_then(|s| CString::new(s).ok());
        let mut c_envs: Vec<(CString, CString)> = Vec::with_capacity(config.env_vars.len() + 2);
        if let (Ok(k), Ok(v)) = (CString::new("TERM"), CString::new("xterm-256color")) {
            c_envs.push((k, v));
        }
        if let (Ok(k), Ok(v)) = (CString::new("COLORTERM"), CString::new("truecolor")) {
            c_envs.push((k, v));
        }
        for (k, v) in &config.env_vars {
            if let (Ok(ck), Ok(cv)) = (CString::new(k.as_str()), CString::new(v.as_str())) {
                c_envs.push((ck, cv));
            }
        }

        let master_fd = open_pty_master()?;
        let slave_name = pts_name(master_fd)?;

        set_pty_winsize(master_fd, cols as u16, rows as u16)?;

        // SAFETY: `fork()` creates a child process; child only invokes async-signal-safe POSIX calls
        // (`setsid`, `open`, `ioctl`, `dup2`, `close`, `setenv`, `execvp`, `_exit`) before exiting.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            let err = io::Error::last_os_error();
            // SAFETY: `master_fd` is a valid open file descriptor owned here.
            unsafe { libc::close(master_fd) };
            return Err(err);
        }

        if pid == 0 {
            run_child_exec(
                &slave_name,
                master_fd,
                c_cwd.as_ref(),
                c_rcfile.as_ref(),
                &c_envs,
            );
        }

        // Parent: configure non-blocking reads on master_fd.
        // SAFETY: `master_fd` is valid; F_GETFL/F_SETFL sets O_NONBLOCK cleanly.
        unsafe {
            let flags = libc::fcntl(master_fd, libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(master_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }

        let grid = Arc::new(Mutex::new(VtGrid::new(cols, rows)));
        let dirty = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let last_output_ms = Arc::new(AtomicU64::new(monotonic_ms()));

        let grid_r = Arc::clone(&grid);
        let dirty_r = Arc::clone(&dirty);
        let shutdown_r = Arc::clone(&shutdown);
        let last_ms_r = Arc::clone(&last_output_ms);
        let reader_thread = std::thread::spawn(move || {
            pty_reader_loop(
                master_fd, pid, grid_r, dirty_r, shutdown_r, last_ms_r, on_dirty,
            );
        });

        Ok(Self {
            master_fd,
            child_pid: pid,
            grid,
            dirty,
            shutdown,
            last_output_ms,
            reader_thread: Some(reader_thread),
        })
    }

    pub fn write_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() || self.shutdown.load(Ordering::Relaxed) {
            return;
        }
        write_all_nonblocking(self.master_fd, bytes);
    }

    pub fn send_line(&self, text: &str) {
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return;
        }
        let use_bp = self.grid.lock().map(|g| g.bracketed_paste).unwrap_or(false);
        if use_bp && trimmed.contains('\n') {
            self.write_bytes(b"\x1b[200~");
            self.write_bytes(trimmed.as_bytes());
            self.write_bytes(b"\x1b[201~\r");
        } else {
            self.write_bytes(trimmed.as_bytes());
            self.write_bytes(b"\r");
        }
    }

    pub fn resize(&self, cols: usize, rows: usize) {
        let cols = cols.max(10);
        let rows = rows.max(4);
        if let Ok(mut g) = self.grid.lock() {
            if g.cols == cols && g.rows == rows {
                return;
            }
            g.resize(cols, rows);
        }
        let _ = set_pty_winsize(self.master_fd, cols as u16, rows as u16);
    }

    #[must_use]
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    #[must_use]
    pub fn child_pid(&self) -> libc::pid_t {
        self.child_pid
    }

    #[must_use]
    pub fn read_screen_text(&self, tail_lines: usize) -> String {
        self.grid
            .lock()
            .map(|g| g.dump_history_and_screen(tail_lines))
            .unwrap_or_default()
    }

    #[must_use]
    pub fn is_alt_screen(&self) -> bool {
        self.grid.lock().map(|g| g.in_alt_screen).unwrap_or(false)
    }

    #[must_use]
    pub fn has_foreground_child(&self) -> bool {
        // SAFETY: `master_fd` is open until `Drop`; `tcgetpgrp` reads the TTY foreground PGID.
        let fg = unsafe { libc::tcgetpgrp(self.master_fd) };
        fg > 0 && fg != self.child_pid
    }

    #[must_use]
    pub fn is_tui_active(&self) -> bool {
        let mode_active = self
            .grid
            .lock()
            .map(|g| g.in_alt_screen || g.bracketed_paste)
            .unwrap_or(false);
        mode_active && (self.is_alt_screen() || self.has_foreground_child())
    }

    #[must_use]
    pub fn dimensions(&self) -> (usize, usize) {
        self.grid
            .lock()
            .map(|g| (g.cols, g.rows))
            .unwrap_or((64, 18))
    }

    #[must_use]
    pub fn ms_since_last_output(&self) -> u64 {
        let last = self.last_output_ms.load(Ordering::Relaxed);
        monotonic_ms().saturating_sub(last)
    }

    #[must_use]
    pub fn exited_code(&self) -> Option<i32> {
        self.grid.lock().ok().and_then(|g| g.exited)
    }

    pub fn write_paste_payload(&self, text: &str) {
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return;
        }
        let use_bp = self.grid.lock().map(|g| g.bracketed_paste).unwrap_or(false);
        if use_bp {
            self.write_bytes(b"\x1b[200~");
            self.write_bytes(trimmed.as_bytes());
            self.write_bytes(b"\x1b[201~");
        } else {
            self.write_bytes(trimmed.as_bytes());
        }
    }

    pub fn scroll_view(&self, delta_lines: isize) {
        if let Ok(mut g) = self.grid.lock() {
            g.scroll_view(delta_lines);
        }
    }
}

impl Drop for PtyTerminal {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // SAFETY: Closing master PTY fd wakes reader poll and sends SIGHUP to child pty group.
        unsafe {
            libc::kill(-self.child_pid, libc::SIGHUP);
            libc::close(self.master_fd);
        }
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        // SAFETY: Reap child non-blocking so no zombie process lingers.
        unsafe {
            let mut status = 0;
            libc::waitpid(self.child_pid, &mut status, libc::WNOHANG);
        }
    }
}

fn open_pty_master() -> io::Result<RawFd> {
    // SAFETY: Standard POSIX PTY allocation followed by grantpt/unlockpt.
    let fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a valid master PTY descriptor.
    if unsafe { libc::grantpt(fd) } != 0 || unsafe { libc::unlockpt(fd) } != 0 {
        let err = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(err);
    }
    Ok(fd)
}

fn pts_name(master_fd: RawFd) -> io::Result<CString> {
    let mut buf = [0i8; 256];
    // SAFETY: `buf` is a 256-byte zeroed stack buffer large enough for `/dev/pts/<N>`.
    if unsafe { libc::ptsname_r(master_fd, buf.as_mut_ptr(), buf.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `ptsname_r` NUL-terminated `buf` on success.
    let cstr = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
    Ok(cstr.to_owned())
}

fn set_pty_winsize(master_fd: RawFd, cols: u16, rows: u16) -> io::Result<()> {
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: `TIOCSWINSZ` accepts a valid `*const libc::winsize`.
    if unsafe { libc::ioctl(master_fd, libc::TIOCSWINSZ, &ws) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn run_child_exec(
    slave_name: &CString,
    master_fd: RawFd,
    c_cwd: Option<&CString>,
    c_rcfile: Option<&CString>,
    c_envs: &[(CString, CString)],
) -> ! {
    // SAFETY: Executed exclusively in the forked child before `execvp`.
    unsafe {
        libc::close(master_fd);
        libc::setsid();

        let slave_fd = libc::open(slave_name.as_ptr(), libc::O_RDWR);
        if slave_fd < 0 {
            libc::_exit(126);
        }
        libc::ioctl(slave_fd, libc::TIOCSCTTY, 0);
        libc::dup2(slave_fd, libc::STDIN_FILENO);
        libc::dup2(slave_fd, libc::STDOUT_FILENO);
        libc::dup2(slave_fd, libc::STDERR_FILENO);
        if slave_fd > 2 {
            libc::close(slave_fd);
        }

        if let Some(dir) = c_cwd {
            libc::chdir(dir.as_ptr());
        }

        for (k, v) in c_envs {
            libc::setenv(k.as_ptr(), v.as_ptr(), 1);
        }

        let shell = CString::new("/bin/bash").unwrap_or_else(|_| libc::_exit(127));
        let arg0 = CString::new("bash").unwrap_or_else(|_| libc::_exit(127));
        let arg_i = CString::new("-i").unwrap_or_else(|_| libc::_exit(127));
        if let Some(rc) = c_rcfile {
            let arg_rc = CString::new("--rcfile").unwrap_or_else(|_| libc::_exit(127));
            let argv = [
                arg0.as_ptr(),
                arg_rc.as_ptr(),
                rc.as_ptr(),
                arg_i.as_ptr(),
                std::ptr::null(),
            ];
            libc::execvp(shell.as_ptr(), argv.as_ptr());
        } else {
            let argv = [arg0.as_ptr(), arg_i.as_ptr(), std::ptr::null()];
            libc::execvp(shell.as_ptr(), argv.as_ptr());
        }
        libc::_exit(127);
    }
}

fn write_all_nonblocking(fd: RawFd, data: &[u8]) {
    let mut offset = 0;
    let mut tries = 0;
    while offset < data.len() && tries < 64 {
        // SAFETY: `fd` is an open master PTY fd; pointer/len come from `data[offset..]`.
        let n = unsafe {
            libc::write(
                fd,
                data[offset..].as_ptr().cast::<libc::c_void>(),
                data.len() - offset,
            )
        };
        if n > 0 {
            offset += n as usize;
            tries = 0;
        } else {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock || err.kind() == io::ErrorKind::Interrupted {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(5));
            } else {
                break;
            }
        }
    }
}

fn pty_reader_loop<F>(
    master_fd: RawFd,
    child_pid: libc::pid_t,
    grid: Arc<Mutex<VtGrid>>,
    dirty: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    last_output_ms: Arc<AtomicU64>,
    on_dirty: F,
) where
    F: Fn() + Send + Sync + 'static,
{
    let mut buf = [0u8; 8192];
    while !shutdown.load(Ordering::Acquire) {
        let mut pfd = libc::pollfd {
            fd: master_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to stack `pollfd` with count 1 and 50ms timeout.
        let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if rc == 0 {
            continue;
        }

        let mut read_any = false;
        let mut eof = false;
        loop {
            // SAFETY: `buf` is a mutable stack slice of 8192 bytes.
            let n = unsafe {
                libc::read(
                    master_fd,
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if n > 0 {
                read_any = true;
                last_output_ms.store(monotonic_ms(), Ordering::Relaxed);
                let replies = if let Ok(mut g) = grid.lock() {
                    g.feed(&buf[..n as usize]);
                    g.take_replies()
                } else {
                    Vec::new()
                };
                for r in replies {
                    write_all_nonblocking(master_fd, &r);
                }
            } else if n == 0 {
                eof = true;
                break;
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                eof = true;
                break;
            }
        }

        if read_any && !dirty.swap(true, Ordering::AcqRel) {
            on_dirty();
        }

        if eof || (pfd.revents & libc::POLLHUP) != 0 {
            let mut status = 0;
            // SAFETY: Reap exited child process.
            let waited = unsafe { libc::waitpid(child_pid, &mut status, libc::WNOHANG) };
            let code = if waited > 0 && libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                0
            };
            if let Ok(mut g) = grid.lock() {
                g.exited = Some(code);
            }
            if !dirty.swap(true, Ordering::AcqRel) {
                on_dirty();
            }
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vt_grid_handles_colors_cursor_and_alt_screen() {
        let mut g = VtGrid::new(40, 10);
        g.feed(b"\x1b[32mhello\x1b[0m world");
        assert_eq!(g.snapshot_text(10), "hello world");
        assert_eq!(g.visible_row(0)[0].style.fg, ansi_16(2, false));

        // Alternate screen preserves primary screen contents
        g.feed(b"\x1b[?1049h\x1b[2;3HALT");
        assert!(g.in_alt_screen);
        assert_eq!(g.visible_row(1)[2].ch, 'A');

        g.feed(b"\x1b[?1049l");
        assert!(!g.in_alt_screen);
        assert_eq!(g.snapshot_text(10), "hello world");
    }

    #[test]
    fn vt_grid_dumps_scrollback_and_screen() {
        let mut g = VtGrid::new(30, 4);
        g.feed(b"line1\r\nline2\r\nline3\r\nline4\r\nline5");
        let full = g.dump_history_and_screen(10);
        assert!(full.contains("line1"));
        assert!(full.contains("line5"));
        let tail = g.dump_history_and_screen(2);
        assert_eq!(tail, "line4\nline5");
    }

    #[test]
    fn vt_grid_answers_dsr_cursor_query() {
        let mut g = VtGrid::new(40, 10);
        g.feed(b"\x1b[3;5H\x1b[6n");
        let replies = g.take_replies();
        assert_eq!(replies, vec![b"\x1b[3;5R".to_vec()]);
    }

    #[test]
    fn pty_spawns_bash_and_executes_command() {
        let term = PtyTerminal::spawn_shell(80, 24, None, || {}).expect("pty spawn");
        term.send_line("echo PTY_LOWLEVEL_OK");
        let mut found = false;
        for _ in 0..40 {
            std::thread::sleep(std::time::Duration::from_millis(40));
            if let Ok(g) = term.grid.lock()
                && g.snapshot_text(24).contains("PTY_LOWLEVEL_OK")
            {
                found = true;
                break;
            }
        }
        assert!(found, "PTY bash failed to echo test token");
    }
}
