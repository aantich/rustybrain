//! Bounds character data before the XML event reader buffers it. The XML
//! reader still validates the document and decodes entities.
use crate::IntakeError;
use std::io::{self, Read};

pub(super) const RESOURCE: &str = "buffered text bytes";

pub(super) struct BoundText<R> {
    reader: R,
    limit: Option<usize>,
    used: usize,
    depth: usize,
    state: State,
    utf16: Option<bool>,
    started: bool,
    pending: Option<u8>,
}

enum State {
    Text,
    ReferenceStart,
    NamedReference {
        token: [u8; 4],
        len: usize,
    },
    NumericStart,
    NumericReference {
        radix: u32,
        value: u32,
    },
    Markup,
    Bang,
    CdataOpen(usize),
    Tag {
        closing: bool,
        slash: bool,
        quote: u16,
    },
    Comment(u8),
    Processing(bool),
    Cdata(u8),
}

impl<R: Read> BoundText<R> {
    pub(super) fn new(reader: R, limit: Option<usize>) -> Self {
        Self {
            reader,
            limit,
            used: 0,
            depth: 0,
            state: State::Text,
            utf16: None,
            started: false,
            pending: None,
        }
    }

    pub(super) fn set_limit(&mut self, limit: usize) {
        self.limit = Some(limit);
    }

    fn byte(&mut self) -> io::Result<Option<u8>> {
        let mut byte = [0];
        Ok((self.reader.read(&mut byte)? != 0).then_some(byte[0]))
    }

    // Numeric references can have arbitrarily many leading zeroes. Suppress
    // those zeroes on the way to the XML parser so its entity buffer stays
    // bounded too. Expanded still charges every byte read from the archive.
    fn account(&mut self, unit: u16, width: usize) -> io::Result<bool> {
        use State::*;
        let mut forward = true;
        self.state = match self.state {
            Text if unit == b'<' as u16 => Markup,
            Text if unit == b'&' as u16 && self.depth != 0 => ReferenceStart,
            Text => {
                if self.depth != 0 {
                    self.charge(width)?;
                }
                Text
            }
            ReferenceStart if unit == u16::from(b'#') => NumericStart,
            ReferenceStart => {
                let mut token = [0; 4];
                token[0] = u8::try_from(unit).map_err(|_| invalid_reference())?;
                NamedReference { token, len: 1 }
            }
            NamedReference { token, len } if unit == b';' as u16 => {
                if !matches!(&token[..len], b"amp" | b"lt" | b"gt" | b"apos" | b"quot") {
                    return Err(invalid_reference());
                }
                self.charge(1)?;
                Text
            }
            NamedReference { mut token, len } => {
                let slot = token.get_mut(len).ok_or_else(invalid_reference)?;
                *slot = u8::try_from(unit).map_err(|_| invalid_reference())?;
                NamedReference {
                    token,
                    len: len + 1,
                }
            }
            NumericStart if unit == u16::from(b'x') => NumericReference {
                radix: 16,
                value: 0,
            },
            NumericReference { value, .. } if unit == u16::from(b';') => {
                let character = char::from_u32(value)
                    .filter(|value| *value != '\0')
                    .ok_or_else(invalid_reference)?;
                self.charge(character.len_utf8())?;
                Text
            }
            NumericStart | NumericReference { .. } => {
                let (radix, value) = match self.state {
                    NumericReference { radix, value } => (radix, value),
                    _ => (10, 0),
                };
                let digit = char::from_u32(u32::from(unit))
                    .and_then(|unit| unit.to_digit(radix))
                    .ok_or_else(invalid_reference)?;
                let value = value * radix + digit;
                if value > 0x10ffff {
                    return Err(invalid_reference());
                }
                forward = value != 0;
                NumericReference { radix, value }
            }
            Markup => {
                self.used = 0;
                match unit {
                    33 => Bang,
                    63 => Processing(false),
                    47 => Tag {
                        closing: true,
                        slash: false,
                        quote: 0,
                    },
                    _ => Tag {
                        closing: false,
                        slash: false,
                        quote: 0,
                    },
                }
            }
            Bang => match unit {
                45 => Comment(0),
                91 => CdataOpen(0),
                _ => {
                    return Err(io::Error::other(IntakeError::InvalidInput(
                        "DOCX XML contains a document type declaration or malformed markup".into(),
                    )));
                }
            },
            CdataOpen(index) if b"CDATA["[index] as u16 == unit => {
                if index == 5 {
                    Cdata(0)
                } else {
                    CdataOpen(index + 1)
                }
            }
            CdataOpen(_) => {
                return Err(io::Error::other(IntakeError::InvalidInput(
                    "malformed DOCX CDATA".into(),
                )));
            }
            Tag {
                closing,
                slash,
                mut quote,
            } => {
                if quote != 0 {
                    if quote == unit {
                        quote = 0;
                    }
                    Tag {
                        closing,
                        slash: false,
                        quote,
                    }
                } else {
                    match unit {
                        62 => {
                            if closing {
                                self.depth = self.depth.saturating_sub(1);
                            } else if !slash {
                                self.depth += 1;
                            }
                            Text
                        }
                        34 | 39 => Tag {
                            closing,
                            slash: false,
                            quote: unit,
                        },
                        _ => Tag {
                            closing,
                            slash: unit == b'/' as u16,
                            quote: 0,
                        },
                    }
                }
            }
            Comment(2) if unit == b'>' as u16 => Text,
            Comment(dashes) if unit == b'-' as u16 => Comment((dashes + 1).min(2)),
            Comment(_) => Comment(0),
            Processing(true) if unit == b'>' as u16 => Text,
            Processing(_) => Processing(unit == b'?' as u16),
            Cdata(2) if unit == b'>' as u16 => Text,
            Cdata(brackets) if unit == b']' as u16 => {
                if brackets == 2 {
                    self.charge(1)?;
                }
                Cdata((brackets + 1).min(2))
            }
            Cdata(brackets) => {
                self.charge(brackets as usize + width)?;
                Cdata(0)
            }
        };
        Ok(forward)
    }

    fn charge(&mut self, bytes: usize) -> io::Result<()> {
        self.used = self
            .used
            .checked_add(bytes)
            .filter(|used| self.limit.is_none_or(|limit| *used <= limit))
            .ok_or_else(|| io::Error::other(IntakeError::LimitExceeded { resource: RESOURCE }))?;
        Ok(())
    }
}

impl<R: Read> Read for BoundText<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.limit.is_none() {
            return self.reader.read(out);
        }
        if let Some(byte) = self.pending.take() {
            out[0] = byte;
            return Ok(1);
        }
        let Some(mut first) = self.byte()? else {
            return Ok(0);
        };
        if !self.started {
            self.started = true;
            // XML parts may use UTF-8 or UTF-16. Retain the original byte
            // stream for the parser, even when budgeting UTF-16 code units.
            if matches!(first, 0 | 0xff | 0xfe | b'<')
                && let Some(second) = self.byte()?
            {
                self.utf16 = match (first, second) {
                    (0, b'<') | (0xfe, 0xff) => Some(false),
                    (b'<', 0) | (0xff, 0xfe) => Some(true),
                    _ => None,
                };
                if let Some(little_endian) = self.utf16 {
                    self.account(utf16([first, second], little_endian), 1)?;
                } else {
                    self.account(first.into(), 1)?;
                    self.account(second.into(), 1)?;
                }
                self.pending = Some(second);
                out[0] = first;
                return Ok(1);
            }
        }
        loop {
            if let Some(little_endian) = self.utf16 {
                let second = self
                    .byte()?
                    .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
                let unit = utf16([first, second], little_endian);
                let width = match unit {
                    0..=0x7f => 1,
                    0x80..=0x7ff | 0xd800..=0xdfff => 2,
                    _ => 3,
                };
                if self.account(unit, width)? {
                    self.pending = Some(second);
                    break;
                }
            } else if self.account(first.into(), 1)? {
                break;
            }
            first = self.byte()?.ok_or_else(invalid_reference)?;
        }
        out[0] = first;
        Ok(1)
    }
}

fn utf16(bytes: [u8; 2], little_endian: bool) -> u16 {
    if little_endian {
        u16::from_le_bytes(bytes)
    } else {
        u16::from_be_bytes(bytes)
    }
}

fn invalid_reference() -> io::Error {
    io::Error::other(IntakeError::InvalidInput(
        "invalid DOCX character reference".into(),
    ))
}
