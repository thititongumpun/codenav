//! Pure-Rust JVM `.class` bytecode parser following JVM Spec Chapter 4.
//! Zero JVM startup, zero `javap` subprocess.

use std::fmt;

pub const ACC_PUBLIC: u16 = 0x0001;
pub const ACC_PRIVATE: u16 = 0x0002;
pub const ACC_PROTECTED: u16 = 0x0004;
pub const ACC_STATIC: u16 = 0x0008;
pub const ACC_FINAL: u16 = 0x0010;
/// Methods only; on a field this bit means volatile.
pub const ACC_BRIDGE: u16 = 0x0040;
pub const ACC_ABSTRACT: u16 = 0x0400;
pub const ACC_INTERFACE: u16 = 0x0200;
pub const ACC_SYNTHETIC: u16 = 0x1000;
pub const ACC_ENUM: u16 = 0x4000;
pub const ACC_ANNOTATION: u16 = 0x2000;

/// Maximum nesting depth allowed for nested annotations and annotation arrays.
pub const MAX_ANNOTATION_DEPTH: usize = 32;

/// Controls whether `Code` attributes are disassembled during class parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseMode<'a> {
    /// Skip `Code` attributes completely and read parameter annotations (for `sig`, `annotations`).
    MetadataOnly,
    /// Skip `Code` attributes completely and read `lambda_types` (for `impl`).
    Impl,
    /// Disassemble `Code` attributes only when the constant pool contains a
    /// `Utf8` entry matching `method_name`.
    Callers { method_name: &'a str },
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub enum CpEntry {
    Empty,
    Utf8(String),
    Integer(i32),
    Float(f32),
    Long(i64),
    Double(f64),
    Class(u16),
    String(u16),
    Fieldref(u16, u16),
    Methodref(u16, u16),
    InterfaceMethodref(u16, u16),
    NameAndType(u16, u16),
    /// Constant pool index of the method or field it points to
    MethodHandle(u16),
    MethodType,
    Dynamic,
    /// NameAndType index
    InvokeDynamic(u16),
    Module,
    Package,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationValue {
    Byte(i8),
    Char(u16),
    Double(f64),
    Float(f32),
    Int(i32),
    Long(i64),
    Short(i16),
    Boolean(bool),
    String(String),
    Enum { type_name: String, const_name: String },
    Class(String),
    Annotation(Annotation),
    Array(Vec<AnnotationValue>),
}

impl AnnotationValue {
    fn shown(&self, name: &str) -> String {
        match self {
            AnnotationValue::String(s) => {
                format!("\"{}\"", redact::value(name, s, redact::Style::Log))
            }
            AnnotationValue::Array(items) => {
                // {"--token", "x"}, {"POSTGRES_PASSWORD", "x"}, @BasicAuth({"user", "x"})
                let label = |i: usize| match items.get(i.wrapping_sub(1)) {
                    Some(AnnotationValue::String(s)) if !s.contains('=') && redact::is_secret_key(s) => s.as_str(),
                    _ => name,
                };
                let login = name.to_ascii_lowercase().contains("auth") && items.len() == 2;
                let label = |i: usize| if login && i == 1 { "password" } else { label(i) };
                let shown = items.iter().enumerate().map(|(i, v)| v.shown(label(i)));
                let items: Vec<String> = shown.collect();
                format!("[{}]", items.join(", "))
            }
            AnnotationValue::Annotation(_) | AnnotationValue::Enum { .. } => self.to_string(),
            other => redact::value(name, &other.to_string(), redact::Style::Log).into_owned(),
        }
    }
}

impl fmt::Display for AnnotationValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnnotationValue::Byte(v) => write!(f, "{v}"),
            AnnotationValue::Char(v) => {
                if let Some(c) = char::from_u32(*v as u32) {
                    write!(f, "'{c}'")
                } else {
                    write!(f, "'\\u{v:04x}'")
                }
            }
            AnnotationValue::Double(v) => write!(f, "{v}"),
            AnnotationValue::Float(v) => write!(f, "{v}f"),
            AnnotationValue::Int(v) => write!(f, "{v}"),
            AnnotationValue::Long(v) => write!(f, "{v}L"),
            AnnotationValue::Short(v) => write!(f, "{v}"),
            AnnotationValue::Boolean(v) => write!(f, "{v}"),
            AnnotationValue::String(_) | AnnotationValue::Array(_) => f.write_str(&self.shown("")),
            AnnotationValue::Enum {
                type_name,
                const_name,
            } => {
                let dotted = descriptor_to_dotted(type_name);
                let simple = simple_class_name(&dotted);
                write!(f, "{simple}.{const_name}")
            }
            AnnotationValue::Class(desc) => write!(f, "{}.class", descriptor_to_dotted(desc)),
            AnnotationValue::Annotation(ann) => write!(f, "{ann}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Annotation {
    /// Internal/dotted binary type name e.g. `javax.persistence.Table`
    pub type_name: String,
    /// Constant-folded element-value pairs
    pub values: Vec<(String, AnnotationValue)>,
}

impl Annotation {
    pub fn simple_name(&self) -> &str {
        simple_class_name(&self.type_name)
    }

    pub fn format_values(&self) -> String {
        if self.values.is_empty() {
            return String::new();
        }
        self.shown_values()
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The values as printed, with secrets masked: `@Property(name="db.password", value="x")`.
    pub fn shown_values(&self) -> Vec<(String, String)> {
        let named = self.values.iter().find_map(|(k, v)| match v {
            AnnotationValue::String(s) if redact::is_name_field(k) && redact::is_secret_key(s) => {
                Some(s.as_str())
            }
            _ => None,
        });
        // @Password("x"), @Encrypt(key="x")
        let kind = self.simple_name();
        let below = format!("{kind}.key");
        let name = |k: &str| match named {
            Some(n) if redact::is_value_field(k) => n.to_string(),
            None if matches!(k, "value" | "key") && redact::is_secret_key(kind) => kind.to_string(),
            None if matches!(k, "value" | "key") && redact::is_secret_key(&below) => below.clone(),
            _ => k.to_string(),
        };
        self.values
            .iter()
            .map(|(k, v)| (k.clone(), v.shown(&name(k))))
            .collect()
    }
}

impl fmt::Display for Annotation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.values.is_empty() {
            write!(f, "@{}", self.simple_name())
        } else {
            write!(f, "@{}({})", self.simple_name(), self.format_values())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
#[allow(clippy::enum_variant_names)]
pub enum InvokeKind {
    InvokeVirtual,
    InvokeSpecial,
    InvokeStatic,
    InvokeInterface,
}

impl InvokeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            InvokeKind::InvokeVirtual => "invokevirtual",
            InvokeKind::InvokeSpecial => "invokespecial",
            InvokeKind::InvokeStatic => "invokestatic",
            InvokeKind::InvokeInterface => "invokeinterface",
        }
    }
}

#[derive(Debug, Clone)]
pub struct InvokeCall {
    pub pc: usize,
    pub line: Option<u16>,
    pub kind: InvokeKind,
    pub owner: String,
    pub name: String,
    pub descriptor: String,
}

/// The annotations on one method parameter.
#[derive(Debug, Clone)]
pub struct ParamAnnotations {
    slot: usize,
    slots: usize,
    pub annotations: Vec<Annotation>,
}

impl ParamAnnotations {
    /// 1-based place in the descriptor. None when the attribute covers another number of
    /// parameters: javac leaves the hidden ones of enum and inner class constructors out.
    pub fn position(&self, descriptor: &str) -> Option<usize> {
        (self.slots == method_arity(descriptor)).then_some(self.slot + 1)
    }
}

#[derive(Debug, Clone)]
pub struct MethodInfo {
    pub access_flags: u16,
    pub name: String,
    pub descriptor: String,
    pub annotations: Vec<Annotation>,
    /// Only the parameters that carry annotations; read in `ParseMode::MetadataOnly`
    pub param_annotations: Vec<ParamAnnotations>,
    pub calls: Vec<InvokeCall>,
}

#[derive(Debug, Clone)]
pub struct FieldInfo {
    pub access_flags: u16,
    pub name: String,
    pub descriptor: String,
    pub annotations: Vec<Annotation>,
}

#[derive(Debug, Clone)]
pub struct ClassFile {
    pub access_flags: u16,
    /// Internal slashed name e.g. `com/example/OrderService`
    pub this_class: String,
    /// Internal slashed superclass name (None for java/lang/Object)
    pub super_class: Option<String>,
    /// Internal slashed interface names
    pub interfaces: Vec<String>,
    pub source_file: Option<String>,
    pub annotations: Vec<Annotation>,
    pub fields: Vec<FieldInfo>,
    pub methods: Vec<MethodInfo>,
    /// `(owner, name, descriptor)` of `Foo::bar` targets with the searched method name
    pub method_refs: Vec<(String, String, String)>,
    /// Types that `invokedynamic` sites return, i.e. the interfaces of lambdas (and `String`);
    /// read in `ParseMode::Impl`
    pub lambda_types: Vec<String>,
}

impl ClassFile {
    pub fn is_interface(&self) -> bool {
        self.access_flags & ACC_INTERFACE != 0
    }

    pub fn is_abstract(&self) -> bool {
        self.access_flags & ACC_ABSTRACT != 0
    }

    pub fn dotted_name(&self) -> String {
        self.this_class.replace('/', ".")
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        let b = *self.data.get(self.pos).ok_or("unexpected EOF reading u8")?;
        self.pos += 1;
        Ok(b)
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let bytes = self.read_bytes(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let bytes = self.read_bytes(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_i32(&mut self) -> Result<i32, String> {
        Ok(self.read_u32()? as i32)
    }

    fn read_i64(&mut self) -> Result<i64, String> {
        let bytes = self.read_bytes(8)?;
        Ok(i64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or("integer overflow reading bytes")?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or("unexpected EOF reading bytes")?;
        self.pos = end;
        Ok(slice)
    }

    fn skip(&mut self, len: usize) -> Result<(), String> {
        let end = self.pos.checked_add(len).ok_or("integer overflow skipping")?;
        if end > self.data.len() {
            return Err("unexpected EOF skipping bytes".to_string());
        }
        self.pos = end;
        Ok(())
    }
}

/// Decode JVM Modified UTF-8 strictly.
/// Handles NUL encoded as `0xC0 0x80`, rejects raw `0x00` bytes, invalid
/// continuation bytes, truncated sequences, overlong encodings, and 4-byte UTF-8.
fn decode_mutf8(bytes: &[u8]) -> Result<String, String> {
    // Fast path: pure ASCII with no raw NUL byte.
    if bytes.iter().all(|&b| (0x01..=0x7F).contains(&b)) {
        return std::str::from_utf8(bytes)
            .map(ToString::to_string)
            .map_err(|e| format!("invalid ASCII in Modified UTF-8: {e}"));
    }

    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x00 {
            return Err("invalid Modified UTF-8: unexpected raw NUL byte".to_string());
        } else if b < 0x80 {
            out.push(b as u16);
            i += 1;
        } else if (0xC0..=0xDF).contains(&b) {
            let b2 = *bytes
                .get(i + 1)
                .ok_or_else(|| "invalid Modified UTF-8: truncated 2-byte sequence".to_string())?;
            if b2 & 0xC0 != 0x80 {
                return Err(format!(
                    "invalid Modified UTF-8: bad continuation byte 0x{b2:02X} in 2-byte sequence"
                ));
            }
            let unit = (((b & 0x1F) as u16) << 6) | ((b2 & 0x3F) as u16);
            // Only 0xC0 0x80 (U+0000) is allowed below 0x80 in Modified UTF-8.
            if unit < 0x80 && !(b == 0xC0 && b2 == 0x80) {
                return Err("invalid Modified UTF-8: overlong 2-byte sequence".to_string());
            }
            out.push(unit);
            i += 2;
        } else if (0xE0..=0xEF).contains(&b) {
            let b2 = *bytes
                .get(i + 1)
                .ok_or_else(|| "invalid Modified UTF-8: truncated 3-byte sequence".to_string())?;
            let b3 = *bytes
                .get(i + 2)
                .ok_or_else(|| "invalid Modified UTF-8: truncated 3-byte sequence".to_string())?;
            if b2 & 0xC0 != 0x80 || b3 & 0xC0 != 0x80 {
                return Err(format!(
                    "invalid Modified UTF-8: bad continuation byte in 3-byte sequence (0x{b2:02X}, 0x{b3:02X})"
                ));
            }
            let unit = (((b & 0x0F) as u16) << 12)
                | (((b2 & 0x3F) as u16) << 6)
                | ((b3 & 0x3F) as u16);
            if unit < 0x0800 {
                return Err("invalid Modified UTF-8: overlong 3-byte sequence".to_string());
            }
            out.push(unit);
            i += 3;
        } else {
            return Err(format!(
                "invalid Modified UTF-8: invalid lead byte 0x{b:02X}"
            ));
        }
    }
    Ok(String::from_utf16_lossy(&out))
}

fn cp_str(cp: &[CpEntry], idx: u16) -> Result<&str, String> {
    match cp.get(idx as usize) {
        Some(CpEntry::Utf8(s)) => Ok(s),
        _ => Err(format!("constant pool index {idx} is not Utf8")),
    }
}

fn cp_utf8(cp: &[CpEntry], idx: u16) -> Result<String, String> {
    cp_str(cp, idx).map(str::to_string)
}

fn cp_class_name(cp: &[CpEntry], idx: u16) -> Result<String, String> {
    match cp.get(idx as usize) {
        Some(CpEntry::Class(name_idx)) => cp_utf8(cp, *name_idx),
        _ => Err(format!("constant pool index {idx} is not Class")),
    }
}

fn cp_member_ref(cp: &[CpEntry], idx: u16) -> Option<(String, String, String)> {
    let (class_idx, nat_idx) = match cp.get(idx as usize)? {
        CpEntry::Methodref(c, n) | CpEntry::InterfaceMethodref(c, n) | CpEntry::Fieldref(c, n) => {
            (*c, *n)
        }
        _ => return None,
    };
    let owner = cp_class_name(cp, class_idx).ok()?;
    let (name_idx, desc_idx) = match cp.get(nat_idx as usize)? {
        CpEntry::NameAndType(n, d) => (*n, *d),
        _ => return None,
    };
    let name = cp_utf8(cp, name_idx).ok()?;
    let desc = cp_utf8(cp, desc_idx).ok()?;
    Some((owner, name, desc))
}

pub fn descriptor_to_dotted(desc: &str) -> String {
    let s = desc.trim();
    if let Some(inner) = s.strip_prefix('L').and_then(|x| x.strip_suffix(';')) {
        inner.replace('/', ".")
    } else if let Some(rest) = s.strip_prefix('[') {
        format!("{}[]", descriptor_to_dotted(rest))
    } else {
        match s {
            "B" => "byte".to_string(),
            "C" => "char".to_string(),
            "D" => "double".to_string(),
            "F" => "float".to_string(),
            "I" => "int".to_string(),
            "J" => "long".to_string(),
            "S" => "short".to_string(),
            "Z" => "boolean".to_string(),
            "V" => "void".to_string(),
            other => other.replace('/', "."),
        }
    }
}

pub fn simple_class_name(name: &str) -> &str {
    name.rsplit(['/', '.']).next().unwrap_or(name)
}

/// Count parameter arity from a JVM method descriptor, e.g. `(Ljava/lang/String;J)V` -> `2`.
pub fn method_arity(desc: &str) -> usize {
    let bytes = desc.as_bytes();
    let mut i = match bytes.iter().position(|&b| b == b'(') {
        Some(p) => p + 1,
        None => return 0,
    };
    let mut count = 0;
    while i < bytes.len() && bytes[i] != b')' {
        match bytes[i] {
            b'[' => {
                i += 1;
            }
            b'L' => {
                while i < bytes.len() && bytes[i] != b';' {
                    i += 1;
                }
                i += 1;
                count += 1;
            }
            b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' => {
                i += 1;
                count += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    count
}

fn parse_element_value(
    r: &mut Reader<'_>,
    cp: &[CpEntry],
    depth: usize,
) -> Result<AnnotationValue, String> {
    if depth > MAX_ANNOTATION_DEPTH {
        return Err(format!(
            "annotation nesting depth exceeds maximum of {MAX_ANNOTATION_DEPTH}"
        ));
    }
    let tag = r.read_u8()?;
    match tag {
        b'B' => {
            let idx = r.read_u16()?;
            match cp.get(idx as usize) {
                Some(CpEntry::Integer(v)) => Ok(AnnotationValue::Byte(*v as i8)),
                _ => Err(format!("invalid Byte annotation value index {idx}")),
            }
        }
        b'C' => {
            let idx = r.read_u16()?;
            match cp.get(idx as usize) {
                Some(CpEntry::Integer(v)) => Ok(AnnotationValue::Char(*v as u16)),
                _ => Err(format!("invalid Char annotation value index {idx}")),
            }
        }
        b'D' => {
            let idx = r.read_u16()?;
            match cp.get(idx as usize) {
                Some(CpEntry::Double(v)) => Ok(AnnotationValue::Double(*v)),
                _ => Err(format!("invalid Double annotation value index {idx}")),
            }
        }
        b'F' => {
            let idx = r.read_u16()?;
            match cp.get(idx as usize) {
                Some(CpEntry::Float(v)) => Ok(AnnotationValue::Float(*v)),
                _ => Err(format!("invalid Float annotation value index {idx}")),
            }
        }
        b'I' => {
            let idx = r.read_u16()?;
            match cp.get(idx as usize) {
                Some(CpEntry::Integer(v)) => Ok(AnnotationValue::Int(*v)),
                _ => Err(format!("invalid Int annotation value index {idx}")),
            }
        }
        b'J' => {
            let idx = r.read_u16()?;
            match cp.get(idx as usize) {
                Some(CpEntry::Long(v)) => Ok(AnnotationValue::Long(*v)),
                _ => Err(format!("invalid Long annotation value index {idx}")),
            }
        }
        b'S' => {
            let idx = r.read_u16()?;
            match cp.get(idx as usize) {
                Some(CpEntry::Integer(v)) => Ok(AnnotationValue::Short(*v as i16)),
                _ => Err(format!("invalid Short annotation value index {idx}")),
            }
        }
        b'Z' => {
            let idx = r.read_u16()?;
            match cp.get(idx as usize) {
                Some(CpEntry::Integer(v)) => Ok(AnnotationValue::Boolean(*v != 0)),
                _ => Err(format!("invalid Boolean annotation value index {idx}")),
            }
        }
        b's' => {
            let idx = r.read_u16()?;
            Ok(AnnotationValue::String(cp_utf8(cp, idx)?))
        }
        b'e' => {
            let type_idx = r.read_u16()?;
            let const_idx = r.read_u16()?;
            Ok(AnnotationValue::Enum {
                type_name: cp_utf8(cp, type_idx)?,
                const_name: cp_utf8(cp, const_idx)?,
            })
        }
        b'c' => {
            let class_idx = r.read_u16()?;
            Ok(AnnotationValue::Class(cp_utf8(cp, class_idx)?))
        }
        b'@' => Ok(AnnotationValue::Annotation(parse_annotation(
            r,
            cp,
            depth + 1,
        )?)),
        b'[' => {
            let count = r.read_u16()?;
            let mut items = Vec::with_capacity((count as usize).min(1024));
            for _ in 0..count {
                items.push(parse_element_value(r, cp, depth + 1)?);
            }
            Ok(AnnotationValue::Array(items))
        }
        other => Err(format!("unknown annotation element_value tag: {other}")),
    }
}

fn parse_annotation(
    r: &mut Reader<'_>,
    cp: &[CpEntry],
    depth: usize,
) -> Result<Annotation, String> {
    if depth > MAX_ANNOTATION_DEPTH {
        return Err(format!(
            "annotation nesting depth exceeds maximum of {MAX_ANNOTATION_DEPTH}"
        ));
    }
    let type_idx = r.read_u16()?;
    let type_name = descriptor_to_dotted(cp_str(cp, type_idx)?);
    let num_pairs = r.read_u16()?;
    let mut values = Vec::with_capacity((num_pairs as usize).min(1024));
    for _ in 0..num_pairs {
        let name_idx = r.read_u16()?;
        let name = cp_utf8(cp, name_idx)?;
        let val = parse_element_value(r, cp, depth)?;
        values.push((name, val));
    }
    Ok(Annotation { type_name, values })
}

fn parse_runtime_visible_annotations(data: &[u8], cp: &[CpEntry]) -> Result<Vec<Annotation>, String> {
    parse_annotation_list(&mut Reader::new(data), cp)
}

fn parse_annotation_list(r: &mut Reader<'_>, cp: &[CpEntry]) -> Result<Vec<Annotation>, String> {
    let num = r.read_u16()?;
    let mut anns = Vec::with_capacity((num as usize).min(1024));
    for _ in 0..num {
        anns.push(parse_annotation(r, cp, 0)?);
    }
    Ok(anns)
}

/// Adds one `Runtime(In)VisibleParameterAnnotations` attribute to `params`.
fn parse_parameter_annotations(
    data: &[u8],
    cp: &[CpEntry],
    params: &mut Vec<ParamAnnotations>,
) -> Result<(), String> {
    let mut r = Reader::new(data);
    let slots = r.read_u8()? as usize;
    for slot in 0..slots {
        let annotations = parse_annotation_list(&mut r, cp)?;
        if annotations.is_empty() {
            continue;
        }
        match params.iter_mut().find(|p| (p.slot, p.slots) == (slot, slots)) {
            Some(p) => p.annotations.extend(annotations),
            None => params.push(ParamAnnotations { slot, slots, annotations }),
        }
    }
    params.sort_by_key(|p| p.slot);
    Ok(())
}

fn parse_line_number_table(data: &[u8]) -> Result<Vec<(u16, u16)>, String> {
    let mut r = Reader::new(data);
    let count = r.read_u16()?;
    let mut table = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let start_pc = r.read_u16()?;
        let line_no = r.read_u16()?;
        table.push((start_pc, line_no));
    }
    table.sort_by_key(|&(pc, _)| pc);
    Ok(table)
}

fn lookup_line(table: &[(u16, u16)], pc: usize) -> Option<u16> {
    let pc_u16 = u16::try_from(pc).ok()?;
    let idx = table.partition_point(|&(start_pc, _)| start_pc <= pc_u16);
    if idx == 0 {
        None
    } else {
        Some(table[idx - 1].1)
    }
}

/// Exact JVM opcode instruction length (for fixed-length opcodes).
/// Variable-length opcodes (0xAA tableswitch, 0xAB lookupswitch, 0xC4 wide) are handled inline.
fn fixed_opcode_len(op: u8) -> usize {
    match op {
        // 1-byte opcodes
        0x00..=0x0F | 0x1A..=0x35 | 0x3B..=0x83 | 0x85..=0x98 | 0xAC..=0xB1 | 0xBE..=0xBF | 0xC2..=0xC3 | 0xCA | 0xFE..=0xFF => 1,
        // 2-byte opcodes
        0x10 | 0x12 | 0x15..=0x19 | 0x36..=0x3A | 0xA9 | 0xBC => 2,
        // 3-byte opcodes
        0x11 | 0x13..=0x14 | 0x84 | 0x99..=0xA8 | 0xB2..=0xB8 | 0xBB | 0xBD | 0xC0..=0xC1 | 0xC6..=0xC7 => 3,
        // 4-byte opcode: multianewarray
        0xC5 => 4,
        // 5-byte opcodes: invokeinterface, invokedynamic, goto_w, jsr_w
        0xB9 | 0xBA | 0xC8 | 0xC9 => 5,
        _ => 1,
    }
}

fn parse_code_attribute(data: &[u8], cp: &[CpEntry]) -> Result<Vec<InvokeCall>, String> {
    let mut r = Reader::new(data);
    let _max_stack = r.read_u16()?;
    let _max_locals = r.read_u16()?;
    let code_len = r.read_u32()? as usize;
    let code = r.read_bytes(code_len)?;

    let exc_len = r.read_u16()? as usize;
    r.skip(exc_len * 8)?;

    let attr_count = r.read_u16()?;
    let mut line_table: Vec<(u16, u16)> = Vec::new();
    for _ in 0..attr_count {
        let name_idx = r.read_u16()?;
        let len = r.read_u32()? as usize;
        let payload = r.read_bytes(len)?;
        if let Ok(name) = cp_str(cp, name_idx) {
            if name == "LineNumberTable" {
                if let Ok(t) = parse_line_number_table(payload) {
                    line_table = t;
                }
            }
        }
    }

    let mut calls = Vec::new();
    let mut pc = 0usize;
    while pc < code.len() {
        let op = code[pc];
        match op {
            0xB6..=0xB9 => {
                if pc + 2 >= code.len() {
                    break;
                }
                let cp_idx = u16::from_be_bytes([code[pc + 1], code[pc + 2]]);
                let kind = match op {
                    0xB6 => InvokeKind::InvokeVirtual,
                    0xB7 => InvokeKind::InvokeSpecial,
                    0xB8 => InvokeKind::InvokeStatic,
                    0xB9 => InvokeKind::InvokeInterface,
                    _ => unreachable!(),
                };
                if let Some((owner, name, descriptor)) = cp_member_ref(cp, cp_idx) {
                    calls.push(InvokeCall {
                        pc,
                        line: lookup_line(&line_table, pc),
                        kind,
                        owner,
                        name,
                        descriptor,
                    });
                }
                pc += if op == 0xB9 { 5 } else { 3 };
            }
            0xAA => {
                // tableswitch: pad to 4-byte boundary from pc+1
                let pad = (4 - ((pc + 1) % 4)) % 4;
                let base = pc + 1 + pad;
                if base + 12 > code.len() {
                    break;
                }
                let low = i32::from_be_bytes([code[base + 4], code[base + 5], code[base + 6], code[base + 7]]);
                let high = i32::from_be_bytes([code[base + 8], code[base + 9], code[base + 10], code[base + 11]]);
                let n = (high as i64 - low as i64 + 1).max(0) as usize;
                pc = base + 12 + n * 4;
            }
            0xAB => {
                // lookupswitch
                let pad = (4 - ((pc + 1) % 4)) % 4;
                let base = pc + 1 + pad;
                if base + 8 > code.len() {
                    break;
                }
                let npairs = i32::from_be_bytes([code[base + 4], code[base + 5], code[base + 6], code[base + 7]]).max(0) as usize;
                pc = base + 8 + npairs * 8;
            }
            0xC4 => {
                // wide
                if pc + 1 >= code.len() {
                    break;
                }
                let sub = code[pc + 1];
                pc += if sub == 0x84 { 6 } else { 4 };
            }
            _ => {
                pc += fixed_opcode_len(op);
            }
        }
    }

    Ok(calls)
}

/// Parse a JVM `.class` byte slice using the given `ParseMode` to avoid
/// disassembling `Code` attributes when unnecessary.
pub fn parse_class_with_mode(bytes: &[u8], mode: ParseMode<'_>) -> Result<ClassFile, String> {
    let mut r = Reader::new(bytes);
    let magic = r.read_u32()?;
    if magic != 0xCAFE_BABE {
        return Err(format!("invalid class magic: 0x{magic:08X}"));
    }

    let _minor_version = r.read_u16()?;
    let _major_version = r.read_u16()?;

    let cp_count = r.read_u16()? as usize;
    let mut cp = vec![CpEntry::Empty; cp_count];
    let mut i = 1usize;
    while i < cp_count {
        let tag = r.read_u8()?;
        match tag {
            1 => {
                let len = r.read_u16()? as usize;
                let raw = r.read_bytes(len)?;
                cp[i] = CpEntry::Utf8(decode_mutf8(raw)?);
            }
            3 => {
                cp[i] = CpEntry::Integer(r.read_i32()?);
            }
            4 => {
                cp[i] = CpEntry::Float(f32::from_bits(r.read_u32()?));
            }
            5 => {
                cp[i] = CpEntry::Long(r.read_i64()?);
                i += 1; // Long occupies two slots
            }
            6 => {
                cp[i] = CpEntry::Double(f64::from_bits(r.read_i64()? as u64));
                i += 1; // Double occupies two slots
            }
            7 => {
                cp[i] = CpEntry::Class(r.read_u16()?);
            }
            8 => {
                cp[i] = CpEntry::String(r.read_u16()?);
            }
            9 => {
                cp[i] = CpEntry::Fieldref(r.read_u16()?, r.read_u16()?);
            }
            10 => {
                cp[i] = CpEntry::Methodref(r.read_u16()?, r.read_u16()?);
            }
            11 => {
                cp[i] = CpEntry::InterfaceMethodref(r.read_u16()?, r.read_u16()?);
            }
            12 => {
                cp[i] = CpEntry::NameAndType(r.read_u16()?, r.read_u16()?);
            }
            15 => {
                r.skip(1)?;
                cp[i] = CpEntry::MethodHandle(r.read_u16()?);
            }
            16 => {
                r.skip(2)?;
                cp[i] = CpEntry::MethodType;
            }
            17 => {
                r.skip(4)?;
                cp[i] = CpEntry::Dynamic;
            }
            18 => {
                r.skip(2)?;
                cp[i] = CpEntry::InvokeDynamic(r.read_u16()?);
            }
            19 => {
                r.skip(2)?;
                cp[i] = CpEntry::Module;
            }
            20 => {
                r.skip(2)?;
                cp[i] = CpEntry::Package;
            }
            other => return Err(format!("unsupported constant pool tag {other} at index {i}")),
        }
        i += 1;
    }

    let access_flags = r.read_u16()?;
    let this_class_idx = r.read_u16()?;
    let this_class = cp_class_name(&cp, this_class_idx)?;

    let super_class_idx = r.read_u16()?;
    let super_class = if super_class_idx == 0 {
        None
    } else {
        Some(cp_class_name(&cp, super_class_idx)?)
    };

    let if_count = r.read_u16()? as usize;
    let mut interfaces = Vec::with_capacity(if_count);
    for _ in 0..if_count {
        let idx = r.read_u16()?;
        interfaces.push(cp_class_name(&cp, idx)?);
    }

    let fields_count = r.read_u16()? as usize;
    let mut fields = Vec::with_capacity(fields_count);
    for _ in 0..fields_count {
        let f_flags = r.read_u16()?;
        let f_name = cp_utf8(&cp, r.read_u16()?)?;
        let f_desc = cp_utf8(&cp, r.read_u16()?)?;
        let f_attr_count = r.read_u16()? as usize;
        let mut f_anns = Vec::new();
        for _ in 0..f_attr_count {
            let a_name = cp_str(&cp, r.read_u16()?)?;
            let a_len = r.read_u32()? as usize;
            let payload = r.read_bytes(a_len)?;
            if a_name == "RuntimeVisibleAnnotations" {
                f_anns.extend(parse_runtime_visible_annotations(payload, &cp)?);
            }
        }
        fields.push(FieldInfo {
            access_flags: f_flags,
            name: f_name,
            descriptor: f_desc,
            annotations: f_anns,
        });
    }

    let should_parse_code = match mode {
        ParseMode::MetadataOnly | ParseMode::Impl => false,
        ParseMode::Callers { method_name } => cp
            .iter()
            .any(|e| matches!(e, CpEntry::Utf8(s) if s == method_name)),
    };

    let mut method_refs = Vec::new();
    if let ParseMode::Callers { method_name } = mode {
        for e in cp.iter().filter(|_| should_parse_code) {
            let CpEntry::MethodHandle(target) = e else { continue };
            if !matches!(cp.get(*target as usize), Some(CpEntry::Fieldref(..))) {
                method_refs.extend(cp_member_ref(&cp, *target).filter(|(_, n, _)| n == method_name));
            }
        }
    }
    let mut lambda_types: Vec<String> = Vec::new();
    for e in cp.iter().filter(|_| mode == ParseMode::Impl) {
        let CpEntry::InvokeDynamic(nat) = e else { continue };
        let Some(CpEntry::NameAndType(_, desc)) = cp.get(*nat as usize) else { continue };
        let Some(CpEntry::Utf8(desc)) = cp.get(*desc as usize) else { continue };
        let returned = desc.rsplit_once(")L").and_then(|(_, t)| t.strip_suffix(';'));
        if let Some(t) = returned.filter(|t| !lambda_types.iter().any(|seen| seen == t)) {
            lambda_types.push(t.to_string());
        }
    }

    let methods_count = r.read_u16()? as usize;
    let mut methods = Vec::with_capacity(methods_count);
    for _ in 0..methods_count {
        let m_flags = r.read_u16()?;
        let m_name = cp_utf8(&cp, r.read_u16()?)?;
        let m_desc = cp_utf8(&cp, r.read_u16()?)?;
        let m_attr_count = r.read_u16()? as usize;
        let mut m_anns = Vec::new();
        let mut m_param_anns = Vec::new();
        let mut m_calls = Vec::new();
        for _ in 0..m_attr_count {
            let a_name = cp_str(&cp, r.read_u16()?)?;
            let a_len = r.read_u32()? as usize;
            let payload = r.read_bytes(a_len)?;
            match a_name {
                "Code" if should_parse_code => {
                    m_calls = parse_code_attribute(payload, &cp)?;
                }
                "RuntimeVisibleAnnotations" => {
                    m_anns.extend(parse_runtime_visible_annotations(payload, &cp)?);
                }
                "RuntimeVisibleParameterAnnotations" | "RuntimeInvisibleParameterAnnotations"
                    if mode == ParseMode::MetadataOnly =>
                {
                    parse_parameter_annotations(payload, &cp, &mut m_param_anns)?;
                }
                _ => {}
            }
        }
        methods.push(MethodInfo {
            access_flags: m_flags,
            name: m_name,
            descriptor: m_desc,
            annotations: m_anns,
            param_annotations: m_param_anns,
            calls: m_calls,
        });
    }

    let class_attr_count = r.read_u16()? as usize;
    let mut source_file = None;
    let mut annotations = Vec::new();
    for _ in 0..class_attr_count {
        let a_name = cp_str(&cp, r.read_u16()?)?;
        let a_len = r.read_u32()? as usize;
        let payload = r.read_bytes(a_len)?;
        match a_name {
            "SourceFile" if payload.len() == 2 => {
                let sf_idx = u16::from_be_bytes([payload[0], payload[1]]);
                source_file = cp_utf8(&cp, sf_idx).ok();
            }
            "RuntimeVisibleAnnotations" => {
                annotations.extend(parse_runtime_visible_annotations(payload, &cp)?);
            }
            _ => {}
        }
    }

    Ok(ClassFile {
        access_flags,
        this_class,
        super_class,
        interfaces,
        source_file,
        annotations,
        fields,
        methods,
        method_refs,
        lambda_types,
    })
}

pub fn format_access_flags(flags: u16) -> String {
    let mut out = Vec::new();
    if flags & ACC_PUBLIC != 0 {
        out.push("public");
    } else if flags & ACC_PRIVATE != 0 {
        out.push("private");
    } else if flags & ACC_PROTECTED != 0 {
        out.push("protected");
    }
    if flags & ACC_STATIC != 0 {
        out.push("static");
    }
    if flags & ACC_ABSTRACT != 0 && flags & ACC_INTERFACE == 0 {
        out.push("abstract");
    }
    if flags & ACC_FINAL != 0 {
        out.push("final");
    }
    if flags & ACC_SYNTHETIC != 0 {
        out.push("synthetic");
    }
    if flags & ACC_ANNOTATION != 0 {
        out.push("@interface");
    } else if flags & ACC_INTERFACE != 0 {
        out.push("interface");
    } else if flags & ACC_ENUM != 0 {
        out.push("enum");
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_method_arity_and_formats_descriptors() {
        assert_eq!(method_arity("()V"), 0);
        assert_eq!(method_arity("(Ljava/lang/String;JLjava/lang/String;)V"), 3);
        assert_eq!(method_arity("([I[[Ljava/lang/Object;ZD)Z"), 4);
        assert_eq!(descriptor_to_dotted("Ljava/lang/String;"), "java.lang.String");
        assert_eq!(descriptor_to_dotted("[J"), "long[]");
    }

    #[test]
    fn walks_tableswitch_without_false_hits() {
        let cp = vec![
            CpEntry::Empty,
            CpEntry::Utf8("LineNumberTable".to_string()),
            CpEntry::Utf8("com/example/Foo".to_string()),
            CpEntry::Class(2),
            CpEntry::Utf8("bar".to_string()),
            CpEntry::Utf8("()V".to_string()),
            CpEntry::NameAndType(4, 5),
            CpEntry::Methodref(3, 6),
        ];
        // pc=0: tableswitch (0xAA), pad=3 bytes, default=0, low=0, high=0, offset contains fake 0xB6
        // pc=20: real invokevirtual #7 (0xB6 0x00 0x07)
        // pc=23: return (0xB1)
        let mut code = vec![0xAA, 0, 0, 0];
        code.extend_from_slice(&0i32.to_be_bytes());
        code.extend_from_slice(&0i32.to_be_bytes());
        code.extend_from_slice(&0i32.to_be_bytes());
        code.extend_from_slice(&[0x00, 0xB6, 0x00, 0x07]);
        code.extend_from_slice(&[0xB6, 0x00, 0x07]);
        code.push(0xB1);

        let mut attr = Vec::new();
        attr.extend_from_slice(&1u16.to_be_bytes());
        attr.extend_from_slice(&1u16.to_be_bytes());
        attr.extend_from_slice(&(code.len() as u32).to_be_bytes());
        attr.extend_from_slice(&code);
        attr.extend_from_slice(&0u16.to_be_bytes());
        attr.extend_from_slice(&0u16.to_be_bytes());

        let calls = parse_code_attribute(&attr, &cp).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].pc, 20);
        assert_eq!(calls[0].name, "bar");
    }

    #[test]
    fn rejects_excessively_nested_annotations_and_arrays() {
        let cp = vec![
            CpEntry::Empty,
            CpEntry::Utf8("Lcom/example/Nest;".to_string()),
            CpEntry::Utf8("value".to_string()),
        ];

        // Build nested annotation: depth = MAX_ANNOTATION_DEPTH + 1 (33 nested @ inside top-level)
        let depth = MAX_ANNOTATION_DEPTH + 1;
        let mut ann_data = Vec::new();
        ann_data.extend_from_slice(&1u16.to_be_bytes()); // num_annotations = 1
        for _ in 0..depth {
            ann_data.extend_from_slice(&1u16.to_be_bytes()); // type_idx
            ann_data.extend_from_slice(&1u16.to_be_bytes()); // num_element_value_pairs = 1
            ann_data.extend_from_slice(&2u16.to_be_bytes()); // element_name_idx ("value")
            ann_data.push(b'@');
        }
        // Innermost annotation with 0 pairs
        ann_data.extend_from_slice(&1u16.to_be_bytes());
        ann_data.extend_from_slice(&0u16.to_be_bytes());

        let err = parse_runtime_visible_annotations(&ann_data, &cp).unwrap_err();
        assert!(
            err.contains("nesting depth"),
            "unexpected error for nested annotations: {err}"
        );

        // Build nested array value: depth = MAX_ANNOTATION_DEPTH + 1
        let mut arr_data = Vec::new();
        arr_data.extend_from_slice(&1u16.to_be_bytes()); // num_annotations = 1
        arr_data.extend_from_slice(&1u16.to_be_bytes()); // type_idx
        arr_data.extend_from_slice(&1u16.to_be_bytes()); // num_pairs = 1
        arr_data.extend_from_slice(&2u16.to_be_bytes()); // element_name_idx
        for _ in 0..depth {
            arr_data.push(b'[');
            arr_data.extend_from_slice(&1u16.to_be_bytes()); // array len = 1
        }
        arr_data.push(b's');
        arr_data.extend_from_slice(&2u16.to_be_bytes());

        let err = parse_runtime_visible_annotations(&arr_data, &cp).unwrap_err();
        assert!(
            err.contains("nesting depth"),
            "unexpected error for nested arrays: {err}"
        );
    }

    #[test]
    fn numbers_a_parameter_only_when_the_attribute_covers_the_descriptor() {
        let cp = vec![
            CpEntry::Empty,
            CpEntry::Utf8("Lcom/example/A;".to_string()),
            CpEntry::Utf8("Lcom/example/B;".to_string()),
        ];
        // u1 num_parameters, then per parameter a u2 count of (u2 type, u2 pairs)
        let visible = [2, 0, 0, 0, 1, 0, 1, 0, 0];
        let invisible = [2, 0, 1, 0, 2, 0, 0, 0, 1, 0, 2, 0, 0];
        let mut params = Vec::new();
        parse_parameter_annotations(&visible, &cp, &mut params).unwrap();
        parse_parameter_annotations(&invisible, &cp, &mut params).unwrap();
        let shown = |desc: &str| {
            let one = |p: &ParamAnnotations| {
                let names: Vec<_> = p.annotations.iter().map(ToString::to_string).collect();
                (p.position(desc), names.join(" "))
            };
            params.iter().map(one).collect::<Vec<_>>()
        };
        let named = |first, second| vec![(first, "@B".to_string()), (second, "@A @B".to_string())];
        assert_eq!(shown("(J[Ljava/lang/String;)V"), named(Some(1), Some(2)));
        assert_eq!(shown("(Ljava/lang/String;IJI)V"), named(None, None));
        assert_eq!(shown("(I)V"), named(None, None));

        assert!(parse_parameter_annotations(&visible[..8], &cp, &mut Vec::new()).is_err());
    }

    #[test]
    fn validates_modified_utf8_strictly() {
        assert_eq!(decode_mutf8(b"hello/World").unwrap(), "hello/World");
        assert_eq!(decode_mutf8(&[0xC0, 0x80]).unwrap(), "\0");
        assert_eq!(decode_mutf8("สวัสดี".as_bytes()).unwrap(), "สวัสดี");

        // Reject raw NUL byte
        assert!(decode_mutf8(&[b'a', 0x00, b'b']).is_err());
        // Reject bad continuation byte
        assert!(decode_mutf8(&[0xC2, 0x41]).is_err());
        // Reject truncated 2-byte and 3-byte sequences
        assert!(decode_mutf8(&[0xC2]).is_err());
        assert!(decode_mutf8(&[0xE0, 0xA0]).is_err());
        // Reject overlong 2-byte sequence (other than 0xC0 0x80)
        assert!(decode_mutf8(&[0xC1, 0x81]).is_err());
        // Reject 4-byte UTF-8 lead byte
        assert!(decode_mutf8(&[0xF0, 0x9F, 0x98, 0x80]).is_err());
    }
}
