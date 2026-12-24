// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The parser of the Modbus role in a client's certificate, which TLS verification has accepted by then
//!
//! The harness encodes the parts of a certificate that lead to its extensions. It knows the role in a
//! certificate it left as it was, and expects of a damaged one only that the parser doesn't panic.

use arbitrary::Arbitrary;
use rodbus::server::fuzz_modbus_role;

/// What the harness does in one run
#[derive(Arbitrary, Debug)]
pub struct Case {
    /// the fields before the extensions, which the parser skips: a type and any content
    fields: Vec<(u8, Vec<u8>)>,
    extensions: Vec<Extension>,
    /// bytes to change, each at an index
    damage: Vec<(u16, u8)>,
    /// where to cut the certificate short
    cut: Option<u16>,
    /// any bytes to parse as well
    raw: Vec<u8>,
}

#[derive(Arbitrary, Debug)]
struct Extension {
    /// the object identifier of a role, or any other
    other_id: Option<Vec<u8>>,
    /// a change to one byte of it
    id_change: Option<(u8, u8)>,
    critical: Option<bool>,
    value: Value,
}

#[derive(Arbitrary, Debug)]
enum Value {
    Text(String),
    /// a string that may not be UTF-8
    Bytes(Vec<u8>),
    /// anything in place of a string
    Raw(Vec<u8>),
}

/// The content of the object identifier 1.3.6.1.4.1.50316.802.1
const ROLE_ID: [u8; 11] = [0x2B, 6, 1, 4, 1, 0x83, 0x89, 0x0C, 0x86, 0x22, 1];

const BOOLEAN: u8 = 0x01;
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OCTET_STRING: u8 = 0x04;
const OBJECT_ID: u8 = 0x06;
const UTF8_STRING: u8 = 0x0C;
const SEQUENCE: u8 = 0x30;
/// `[3] EXPLICIT`, the tag of the extensions
const EXTENSIONS: u8 = 0xA3;

/// The tags of the fields before the extensions: the version, the serial number, names and such, and the
/// issuer's and the subject's unique identifiers
const FIELDS: [u8; 5] = [0xA0, INTEGER, SEQUENCE, 0x81, 0x82];

/// `content` in DER with `tag`
fn der(tag: u8, content: &[u8]) -> Vec<u8> {
    let length = content.len().to_be_bytes();
    let length = &length[length.iter().take_while(|x| **x == 0).count()..];
    let mut out = vec![tag];
    if content.len() < 0x80 {
        out.push(content.len() as u8);
    } else {
        out.push(0x80 | length.len() as u8);
        out.extend(length);
    }
    out.extend(content);
    out
}

impl Extension {
    fn is_role(&self) -> bool {
        self.id() == ROLE_ID
    }

    fn id(&self) -> Vec<u8> {
        let mut id = self.other_id.clone().unwrap_or(ROLE_ID.to_vec());
        if let (Some((index, mask)), false) = (self.id_change, id.is_empty()) {
            let index = usize::from(index) % id.len();
            id[index] ^= mask;
        }
        id
    }

    /// The role it holds, or `None` if its value isn't one
    fn role(&self) -> Option<&str> {
        match &self.value {
            Value::Text(text) => Some(text),
            Value::Bytes(bytes) => std::str::from_utf8(bytes).ok(),
            Value::Raw(_) => None,
        }
    }

    fn der(&self) -> Vec<u8> {
        let mut fields = der(OBJECT_ID, &self.id());
        if let Some(critical) = self.critical {
            fields.extend(der(BOOLEAN, &[if critical { 0xFF } else { 0 }]));
        }
        let value = match &self.value {
            Value::Text(text) => der(UTF8_STRING, text.as_bytes()),
            Value::Bytes(bytes) => der(UTF8_STRING, bytes),
            Value::Raw(raw) => raw.clone(),
        };
        fields.extend(der(OCTET_STRING, &value));
        der(SEQUENCE, &fields)
    }
}

impl Case {
    fn certificate(&self) -> Vec<u8> {
        let field = |(tag, content): &(u8, Vec<u8>)| der(FIELDS[usize::from(tag % 5)], content);
        let mut fields: Vec<u8> = self.fields.iter().flat_map(field).collect();
        let extensions: Vec<u8> = self.extensions.iter().flat_map(Extension::der).collect();
        fields.extend(der(EXTENSIONS, &der(SEQUENCE, &extensions)));
        let algorithm = der(SEQUENCE, &[]);
        let signature = der(BIT_STRING, &[0]);
        let certificate = [der(SEQUENCE, &fields), algorithm, signature].concat();
        der(SEQUENCE, &certificate)
    }

    /// The role in the certificate as it is, or `None` if it doesn't have one usable role
    fn role(&self) -> Option<&str> {
        let mut roles = self.extensions.iter().filter(|x| x.is_role());
        let role = roles.next()?.role()?;
        (roles.next().is_none() && !role.contains('\0')).then_some(role)
    }
}

/// Whether `raw` may be a whole string, which the harness doesn't read
fn may_be_text(raw: &[u8]) -> bool {
    match raw {
        [UTF8_STRING, length @ 0..0x80, text @ ..] => usize::from(*length) == text.len(),
        [UTF8_STRING, ..] => true,
        _ => false,
    }
}

/// Run `case`, and panic if the parser does or finds the wrong role
pub fn run(case: &Case) {
    let _ = fuzz_modbus_role(&case.raw);
    let mut certificate = case.certificate();
    let whole = certificate.clone();
    for (index, value) in &case.damage {
        let index = usize::from(*index) % certificate.len();
        certificate[index] = *value;
    }
    if let Some(cut) = case.cut {
        certificate.truncate(cut.into());
    }
    let found = fuzz_modbus_role(&certificate);
    let unknown =
        |x: &Extension| x.is_role() && matches!(&x.value, Value::Raw(raw) if may_be_text(raw));
    if !case.extensions.iter().any(unknown) && certificate == whole {
        assert_eq!(found.as_deref(), case.role(), "the wrong role");
    }
}
