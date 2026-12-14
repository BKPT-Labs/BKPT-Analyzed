// SPDX-License-Identifier: GPL-3.0-or-later
//! A bounded line prefix for one ITM stimulus port. Clock metadata belongs to the caller.
#[derive(Default)]
pub struct ItmLine {
    bytes: Vec<u8>,
    clipped: bool,
}

impl ItmLine {
    /// Returns true on a line terminator. Read the completed line before clearing it.
    pub fn push(&mut self, byte: u8) -> bool {
        match byte {
            b'\n' => return true,
            b'\r' => {}
            _ if self.bytes.len() < 16_384 => self.bytes.push(byte),
            _ => self.clipped = true,
        }
        false
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn clipped(&self) -> bool {
        self.clipped
    }
    pub fn clear(&mut self) {
        self.bytes.clear();
        self.clipped = false;
    }
}
