// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 rschiefarch. Part of the Place and Route Plugin for KiCad.
//! Minimal JSON reader and string escaper (no outside crates, so nothing needs downloading).

#[derive(Debug, Clone)]
pub enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

static NULL: J = J::Null;

impl J {
    pub fn get(&self, k: &str) -> &J {
        match self {
            J::Obj(v) => v.iter().find(|(a, _)| a == k).map(|(_, b)| b).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
    pub fn f(&self) -> f64 {
        match self {
            J::Num(x) => *x,
            _ => panic!("expected a number, got {:?}", self),
        }
    }
    pub fn s(&self) -> &str {
        match self {
            J::Str(s) => s,
            _ => panic!("expected a string, got {:?}", self),
        }
    }
    pub fn b(&self) -> bool {
        match self {
            J::Bool(b) => *b,
            J::Null => false,
            _ => panic!("expected a boolean, got {:?}", self),
        }
    }
    pub fn a(&self) -> &[J] {
        match self {
            J::Arr(v) => v,
            J::Null => &[],
            _ => panic!("expected an array, got {:?}", self),
        }
    }
}

pub fn parse(s: &str) -> J {
    let b = s.as_bytes();
    let mut i = 0;
    let v = value(b, &mut i);
    ws(b, &mut i);
    assert!(i == b.len(), "trailing characters at byte {i}");
    v
}

fn ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && (b[*i] as char).is_ascii_whitespace() {
        *i += 1;
    }
}

fn value(b: &[u8], i: &mut usize) -> J {
    ws(b, i);
    match b[*i] {
        b'{' => {
            *i += 1;
            let mut v = Vec::new();
            ws(b, i);
            if b[*i] == b'}' {
                *i += 1;
                return J::Obj(v);
            }
            loop {
                ws(b, i);
                let k = string(b, i);
                ws(b, i);
                assert!(b[*i] == b':', "expected ':' at byte {}", *i);
                *i += 1;
                v.push((k, value(b, i)));
                ws(b, i);
                match b[*i] {
                    b',' => *i += 1,
                    b'}' => {
                        *i += 1;
                        return J::Obj(v);
                    }
                    c => panic!("expected ',' or '}}' at byte {}, got {}", *i, c as char),
                }
            }
        }
        b'[' => {
            *i += 1;
            let mut v = Vec::new();
            ws(b, i);
            if b[*i] == b']' {
                *i += 1;
                return J::Arr(v);
            }
            loop {
                v.push(value(b, i));
                ws(b, i);
                match b[*i] {
                    b',' => *i += 1,
                    b']' => {
                        *i += 1;
                        return J::Arr(v);
                    }
                    c => panic!("expected ',' or ']' at byte {}, got {}", *i, c as char),
                }
            }
        }
        b'"' => J::Str(string(b, i)),
        b't' => {
            *i += 4;
            J::Bool(true)
        }
        b'f' => {
            *i += 5;
            J::Bool(false)
        }
        b'n' => {
            *i += 4;
            J::Null
        }
        _ => {
            let s = *i;
            while *i < b.len() && b"+-0123456789.eE".contains(&b[*i]) {
                *i += 1;
            }
            let t = std::str::from_utf8(&b[s..*i]).unwrap();
            J::Num(t.parse().unwrap_or_else(|_| panic!("bad number {t:?} at byte {s}")))
        }
    }
}

fn string(b: &[u8], i: &mut usize) -> String {
    assert!(b[*i] == b'"', "expected a string at byte {}", *i);
    *i += 1;
    let mut out: Vec<u8> = Vec::new();
    loop {
        let c = b[*i];
        *i += 1;
        match c {
            b'"' => break,
            b'\\' => {
                let e = b[*i];
                *i += 1;
                match e {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'u' => {
                        let h = std::str::from_utf8(&b[*i..*i + 4]).unwrap();
                        *i += 4;
                        let ch = char::from_u32(u32::from_str_radix(h, 16).unwrap()).unwrap_or('?');
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                    other => out.push(other),
                }
            }
            _ => out.push(c),
        }
    }
    String::from_utf8(out).unwrap()
}

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}
