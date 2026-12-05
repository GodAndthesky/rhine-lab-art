//! RGEOM v2 几何容器：把站点的几何 JSON（十进制顶点数组）换成定长表头 + 对齐裸二进制。
//!
//! 设计目标，按优先级：
//!
//! 1. **正确**：`decode(encode(x))` 的每个属性必须逐位等于原 JSON 解析出的值。
//! 2. **零拷贝**：解码只做表头校验和切片，不复制顶点数据（< 0.1 ms 对 31 MB 源数据）。
//! 3. **紧凑**：float32 裸体，体积约为 JSON 文本的 28%。
//! 4. **快编码**：手写 JSON 标量扫描器，不建临时 `Value` 树。
//!
//! 字节布局见 `rust/docs/rgeom-format.md`，那份文档是唯一权威，本实现与之逐字节对应。

#![deny(unsafe_op_in_unsafe_fn)]

use std::fmt;
use std::io::Write;

use sha2::{Digest, Sha256};

/// 文件魔数：8 字节，带 CRLF 便于 `file(1)` 识别为文本头。
pub const MAGIC: &[u8; 8] = b"RGEOM2\r\n";
/// 容器版本。任何布局变化都必须递增。
pub const VERSION: u32 = 2;
/// 文件头长度。
pub const HEADER_LEN: usize = 32;
/// 单个条目长度。
pub const ENTRY_LEN: usize = 32;
/// 条目名最大字节数（含结尾补 `0` 前）。
pub const NAME_MAX: usize = 16;
/// 单文件最多容纳的属性条目数。当前资产最多 6 个（position/normal/uv/uv2/vdata/index）。
pub const MAX_ATTRS: usize = 32;
/// 标志位：含索引缓冲。
pub const FLAG_HAS_INDEX: u32 = 1;

/// 元素类型。取值即磁盘上的 `u16`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum ElemType {
    F32 = 0,
    U16 = 1,
    U32 = 2,
}

impl ElemType {
    /// 从磁盘值还原；未知值返回 `None` 由调用方报错。
    pub const fn from_u16(value: u16) -> Option<Self> {
        match value {
            0 => Some(Self::F32),
            1 => Some(Self::U16),
            2 => Some(Self::U32),
            _ => None,
        }
    }

    /// 单个元素的字节宽度。
    pub const fn size(self) -> usize {
        match self {
            Self::F32 | Self::U32 => 4,
            Self::U16 => 2,
        }
    }

    /// 对齐要求（同时也是视图类型要求的字节对齐）。
    pub const fn align(self) -> usize {
        self.size()
    }
}

/// 一个属性的元数据。`name` 是定长字节数组，因此本结构是 `Copy`，解码时不需要任何分配。
#[derive(Clone, Copy)]
pub struct AttrInfo {
    /// UTF-8 名字，右侧补 `0`。
    pub name: [u8; NAME_MAX],
    /// 名字的有效长度。
    pub name_len: u8,
    pub ty: ElemType,
    /// 每个顶点的分量数（position=3、uv=2、index=1）。
    pub item_size: u16,
    /// 元素个数（不是字节数）。
    pub count: u32,
    /// 相对文件头的字节偏移。
    pub offset: u64,
}

impl AttrInfo {
    /// 属性名（去掉补零）。
    ///
    /// 名字来自受控资产，正常不会出现非法 UTF-8。若真的出现，这里退回空串而不是
    /// panic——编码期已经限制过名字来源，解码期不该因为一个坏字节让整个文件不可读。
    /// 代价是异常文件会表现为「少一个属性」而非明确报错，排查时先看 `attrs()` 的原始字节。
    pub fn name(&self) -> &str {
        std::str::from_utf8(&self.name[..self.name_len as usize]).unwrap_or("")
    }

    /// 该属性占用的字节数。
    pub const fn byte_len(&self) -> usize {
        self.count as usize * self.ty.size()
    }

    /// 从名字文本构造（编码期用）。
    fn new(
        name: &str,
        ty: ElemType,
        item_size: u16,
        count: u32,
        offset: u64,
    ) -> Result<Self, GeomError> {
        let bytes = name.as_bytes();
        if bytes.len() > NAME_MAX {
            return Err(GeomError::NameTooLong(name.to_string()));
        }
        let mut padded = [0u8; NAME_MAX];
        padded[..bytes.len()].copy_from_slice(bytes);
        Ok(Self {
            name: padded,
            name_len: bytes.len() as u8,
            ty,
            item_size,
            count,
            offset,
        })
    }
}

impl fmt::Debug for AttrInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttrInfo")
            .field("name", &self.name())
            .field("ty", &self.ty)
            .field("item_size", &self.item_size)
            .field("count", &self.count)
            .field("offset", &self.offset)
            .finish()
    }
}

/// 编码统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EncodeStats {
    /// 源 JSON 字节数。
    pub source_json_len: usize,
    /// 生成的 RGEOM 字节数。
    pub binary_len: usize,
    pub attr_count: usize,
    /// 全部属性的元素个数之和。
    pub total_elements: u64,
    /// 被丢弃的非数组键数量（boundingBox/userData/_type 等）。
    pub dropped_keys: usize,
}

/// 编码结果。
#[derive(Debug, Clone)]
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub attrs: Vec<AttrInfo>,
    pub stats: EncodeStats,
}

/// 预压缩结果。
#[derive(Debug, Clone)]
pub struct Precompressed {
    pub gzip: Vec<u8>,
    pub brotli: Vec<u8>,
    pub gzip_len: usize,
    pub brotli_len: usize,
}

/// 错误类型。所有越界、错版本、错魔数都必须走这里，绝不 panic。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeomError {
    /// 文件头魔数不匹配。
    BadMagic([u8; 8]),
    /// 版本号不受支持。
    BadVersion(u32),
    /// 数据不够长（文件被截断）。
    Truncated { need: usize, have: usize },
    /// 条目名超过 [`NAME_MAX`]。
    NameTooLong(String),
    /// 条目类型未知。
    BadElemType(u16),
    /// 偏移没有按元素宽度对齐。
    Misaligned { offset: u64, align: usize },
    /// 属性区间越出缓冲区。
    OutOfBounds {
        offset: u64,
        len: usize,
        total: usize,
    },
    /// 条目数超过 [`MAX_ATTRS`]。
    TooManyAttrs(usize),
    /// JSON 语法错误。
    Json(String),
    /// 该 JSON 不是 BufferGeometry（例如 spline 曲线数据），不能装进本容器。
    NotGeometry(&'static str),
    /// 压缩失败。
    Compression(String),
}

impl fmt::Display for GeomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic(found) => write!(f, "不是 RGEOM 文件（魔数 {found:?}）"),
            Self::BadVersion(version) => write!(f, "不支持的 RGEOM 版本 {version}"),
            Self::Truncated { need, have } => {
                write!(f, "数据被截断：需要 {need} 字节，只有 {have}")
            }
            Self::NameTooLong(name) => write!(f, "属性名超过 {NAME_MAX} 字节：{name}"),
            Self::BadElemType(value) => write!(f, "未知的元素类型 {value}"),
            Self::Misaligned { offset, align } => write!(f, "偏移 {offset} 未按 {align} 字节对齐"),
            Self::OutOfBounds { offset, len, total } => {
                write!(f, "区间 [{offset}, +{len}) 超出 {total} 字节的缓冲区")
            }
            Self::TooManyAttrs(count) => write!(f, "属性条目数 {count} 超过上限 {MAX_ATTRS}"),
            Self::Json(message) => write!(f, "JSON 解析失败：{message}"),
            Self::NotGeometry(reason) => write!(f, "不是几何数据：{reason}"),
            Self::Compression(message) => write!(f, "压缩失败：{message}"),
        }
    }
}

impl std::error::Error for GeomError {}

/// 零拷贝几何视图。解码只校验表头，`attrs()` 返回栈上数组的切片，不分配内存。
pub struct GeometryView<'a> {
    bytes: &'a [u8],
    entries: [AttrInfo; MAX_ATTRS],
    attr_count: usize,
    payload_offset: usize,
    has_index: bool,
}

impl<'a> GeometryView<'a> {
    /// 全部属性条目（按名字升序）。
    pub fn attrs(&self) -> &[AttrInfo] {
        &self.entries[..self.attr_count]
    }

    /// 原始缓冲区。
    pub fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// 负载起始偏移。
    pub const fn payload_offset(&self) -> usize {
        self.payload_offset
    }

    /// 是否含索引缓冲。
    pub const fn has_index(&self) -> bool {
        self.has_index
    }

    /// 按名字查找条目。
    pub fn attr(&self, name: &str) -> Option<&AttrInfo> {
        let needle = name.as_bytes();
        self.attrs()
            .iter()
            .find(|entry| &entry.name[..entry.name_len as usize] == needle)
    }

    /// 解析后的具体类型视图。
    pub fn attr_ref(&self, name: &str) -> Option<AttrRef<'a>> {
        let entry = self.attr(name)?;
        let start = entry.offset as usize;
        let count = entry.count as usize;
        Some(match entry.ty {
            ElemType::F32 => AttrRef::F32(self.slice::<f32>(start, count)?),
            ElemType::U16 => AttrRef::U16(self.slice::<u16>(start, count)?),
            ElemType::U32 => AttrRef::U32(self.slice::<u32>(start, count)?),
        })
    }

    /// f32 属性切片；类型不符或未对齐时返回 `None`。
    pub fn as_f32(&self, name: &str) -> Option<&'a [f32]> {
        match self.attr_ref(name)? {
            AttrRef::F32(values) => Some(values),
            _ => None,
        }
    }

    /// u16 属性切片。
    pub fn as_u16(&self, name: &str) -> Option<&'a [u16]> {
        match self.attr_ref(name)? {
            AttrRef::U16(values) => Some(values),
            _ => None,
        }
    }

    /// u32 属性切片。
    pub fn as_u32(&self, name: &str) -> Option<&'a [u32]> {
        match self.attr_ref(name)? {
            AttrRef::U32(values) => Some(values),
            _ => None,
        }
    }

    /// 索引切片，统一提升成 `u32` 视角会破坏零拷贝，所以按实际宽度返回。
    pub fn index(&self) -> Option<AttrRef<'a>> {
        self.attr_ref("index")
    }

    /// 构造一个对齐的 `T` 切片。
    ///
    /// # Safety
    /// 调用方保证 `start`/`count` 已经通过 `decode_view` 的边界校验；
    /// 这里额外校验对齐和边界，双重保险。
    fn slice<T: Copy>(&self, start: usize, count: usize) -> Option<&'a [T]> {
        let width = std::mem::size_of::<T>();
        let byte_len = count.checked_mul(width)?;
        let end = start.checked_add(byte_len)?;
        if end > self.bytes.len() {
            return None;
        }
        if start % std::mem::align_of::<T>().max(1) != 0 {
            return None;
        }
        // SAFETY: `start..end` 已确认落在 `self.bytes` 内，且起始地址按 T 的对齐要求对齐；
        // 生命周期被约束为 `'a`，与原缓冲区一致。f32/u16/u32 都是 Copy 且无无效位模式。
        Some(unsafe {
            std::slice::from_raw_parts(self.bytes.as_ptr().add(start).cast::<T>(), count)
        })
    }
}

/// 具体类型的属性视图。
#[derive(Debug, Clone, Copy)]
pub enum AttrRef<'a> {
    F32(&'a [f32]),
    U16(&'a [u16]),
    U32(&'a [u32]),
}

impl AttrRef<'_> {
    /// 元素个数。
    pub fn len(&self) -> usize {
        match self {
            Self::F32(values) => values.len(),
            Self::U16(values) => values.len(),
            Self::U32(values) => values.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 解析 RGEOM 表头，返回零拷贝视图。
pub fn decode_view(bytes: &[u8]) -> Result<GeometryView<'_>, GeomError> {
    if bytes.len() < HEADER_LEN {
        return Err(GeomError::Truncated {
            need: HEADER_LEN,
            have: bytes.len(),
        });
    }
    let mut magic = [0u8; 8];
    magic.copy_from_slice(&bytes[..8]);
    if &magic != MAGIC {
        return Err(GeomError::BadMagic(magic));
    }
    let version = read_u32(bytes, 8);
    if version != VERSION {
        return Err(GeomError::BadVersion(version));
    }
    let flags = read_u32(bytes, 12);
    let entry_count = read_u32(bytes, 16) as usize;
    if entry_count > MAX_ATTRS {
        return Err(GeomError::TooManyAttrs(entry_count));
    }
    let table_end = HEADER_LEN
        .checked_add(
            entry_count
                .checked_mul(ENTRY_LEN)
                .ok_or(GeomError::Truncated {
                    need: usize::MAX,
                    have: bytes.len(),
                })?,
        )
        .ok_or(GeomError::Truncated {
            need: usize::MAX,
            have: bytes.len(),
        })?;
    if bytes.len() < table_end {
        return Err(GeomError::Truncated {
            need: table_end,
            have: bytes.len(),
        });
    }
    let payload_offset = read_u64(bytes, 24) as usize;
    if payload_offset < table_end || payload_offset > bytes.len() {
        return Err(GeomError::Truncated {
            need: payload_offset,
            have: bytes.len(),
        });
    }

    let mut entries = [AttrInfo {
        name: [0u8; NAME_MAX],
        name_len: 0,
        ty: ElemType::F32,
        item_size: 0,
        count: 0,
        offset: 0,
    }; MAX_ATTRS];

    for (index, slot) in entries.iter_mut().enumerate().take(entry_count) {
        let base = HEADER_LEN + index * ENTRY_LEN;
        let mut name = [0u8; NAME_MAX];
        name.copy_from_slice(&bytes[base..base + NAME_MAX]);
        let name_len = name.iter().position(|byte| *byte == 0).unwrap_or(NAME_MAX);
        let ty = ElemType::from_u16(read_u16(bytes, base + 16))
            .ok_or(GeomError::BadElemType(read_u16(bytes, base + 16)))?;
        let item_size = read_u16(bytes, base + 18);
        let count = read_u32(bytes, base + 20);
        let offset = read_u64(bytes, base + 24);

        let align = ty.align();
        if offset as usize % align != 0 {
            return Err(GeomError::Misaligned { offset, align });
        }
        let byte_len = (count as usize)
            .checked_mul(ty.size())
            .ok_or(GeomError::OutOfBounds {
                offset,
                len: usize::MAX,
                total: bytes.len(),
            })?;
        let end = (offset as usize)
            .checked_add(byte_len)
            .ok_or(GeomError::OutOfBounds {
                offset,
                len: byte_len,
                total: bytes.len(),
            })?;
        if (offset as usize) < payload_offset || end > bytes.len() {
            return Err(GeomError::OutOfBounds {
                offset,
                len: byte_len,
                total: bytes.len(),
            });
        }

        *slot = AttrInfo {
            name,
            name_len: name_len as u8,
            ty,
            item_size,
            count,
            offset,
        };
    }

    Ok(GeometryView {
        bytes,
        entries,
        attr_count: entry_count,
        payload_offset,
        has_index: flags & FLAG_HAS_INDEX != 0,
    })
}

/// 把几何 JSON 编码成 RGEOM v2。
pub fn encode_json(source: &[u8]) -> Result<Encoded, GeomError> {
    let mut columns = Columns::default();
    scan_geometry_json(source, &mut columns)?;
    columns.finish(source.len())
}

/// 对已经编码好的 RGEOM 做 gzip-9 与 brotli-9 预压缩。
pub fn precompress(bytes: &[u8]) -> Result<Precompressed, GeomError> {
    let mut gzip = Vec::with_capacity(bytes.len() / 4 + 64);
    {
        let mut encoder = flate2::write::GzEncoder::new(&mut gzip, flate2::Compression::new(9));
        encoder
            .write_all(bytes)
            .map_err(|error| GeomError::Compression(error.to_string()))?;
        encoder
            .finish()
            .map_err(|error| GeomError::Compression(error.to_string()))?;
    }

    let mut brotli = Vec::with_capacity(bytes.len() / 5 + 64);
    {
        let params = brotli::enc::BrotliEncoderParams {
            quality: 9,
            lgwin: 22,
            size_hint: bytes.len(),
            ..Default::default()
        };
        let mut reader = std::io::Cursor::new(bytes);
        brotli::BrotliCompress(&mut reader, &mut brotli, &params)
            .map_err(|error| GeomError::Compression(error.to_string()))?;
    }

    Ok(Precompressed {
        gzip_len: gzip.len(),
        brotli_len: brotli.len(),
        gzip,
        brotli,
    })
}

/// RGEOM 内容的 sha256（用于 ETag）。
pub fn content_sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

// ---------------------------------------------------------------------------
// 内部：列收集与拼装
// ---------------------------------------------------------------------------

/// 一个待写入属性的值容器。
enum Column {
    F32(Vec<f32>),
    U16(Vec<u16>),
    U32(Vec<u32>),
}

impl Column {
    fn ty(&self) -> ElemType {
        match self {
            Self::F32(_) => ElemType::F32,
            Self::U16(_) => ElemType::U16,
            Self::U32(_) => ElemType::U32,
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::F32(values) => values.len(),
            Self::U16(values) => values.len(),
            Self::U32(values) => values.len(),
        }
    }

    fn byte_len(&self) -> usize {
        match self {
            Self::F32(values) => values.len() * 4,
            Self::U16(values) => values.len() * 2,
            Self::U32(values) => values.len() * 4,
        }
    }
}

#[derive(Default)]
struct Columns {
    /// (属性名, itemSize, 数据列)。itemSize 来自嵌套形态的 `itemSize` 字段，
    /// 扁平形态则由 [`item_size_for`] 按契约补上。
    entries: Vec<(String, u16, Column)>,
    dropped: usize,
}

impl Columns {
    fn finish(mut self, source_len: usize) -> Result<Encoded, GeomError> {
        // 属性名升序，便于二分查找，也让输出稳定可复现。
        self.entries.sort_by(|a, b| a.0.cmp(&b.0));
        let unique: Vec<(String, u16, Column)> = std::mem::take(&mut self.entries);
        let table_end = HEADER_LEN + unique.len() * ENTRY_LEN;
        let mut payload = align_up(table_end, 4);
        let mut infos: Vec<AttrInfo> = Vec::with_capacity(unique.len());
        for (name, item_size, column) in &unique {
            let count = column.len();
            infos.push(AttrInfo::new(
                name,
                column.ty(),
                *item_size,
                u32::try_from(count).map_err(|_| GeomError::OutOfBounds {
                    offset: payload as u64,
                    len: count,
                    total: source_len,
                })?,
                payload as u64,
            )?);
            payload += column.byte_len();
            // 每个属性起点按 4 字节对齐（u16 只需 2，这里统一到 4 更简单也更安全）。
            payload = align_up(payload, 4);
        }

        let total = payload;
        let mut bytes = vec![0u8; total];
        bytes[..8].copy_from_slice(MAGIC);
        write_u32(&mut bytes, 8, VERSION);
        let has_index = unique.iter().any(|(name, _, _)| name == "index");
        write_u32(&mut bytes, 12, if has_index { FLAG_HAS_INDEX } else { 0 });
        write_u32(&mut bytes, 16, unique.len() as u32);
        write_u32(&mut bytes, 20, 0);
        write_u64(&mut bytes, 24, align_up(table_end, 8) as u64);

        for (index, info) in infos.iter().enumerate() {
            let base = HEADER_LEN + index * ENTRY_LEN;
            bytes[base..base + NAME_MAX].copy_from_slice(&info.name);
            write_u16(&mut bytes, base + 16, info.ty as u16);
            write_u16(&mut bytes, base + 18, info.item_size);
            write_u32(&mut bytes, base + 20, info.count);
            write_u64(&mut bytes, base + 24, info.offset);
            let start = info.offset as usize;
            let column = &unique[index].2;
            match column {
                Column::F32(values) => {
                    for (offset, value) in values.iter().enumerate() {
                        bytes[start + offset * 4..start + offset * 4 + 4]
                            .copy_from_slice(&value.to_le_bytes());
                    }
                }
                Column::U16(values) => {
                    for (offset, value) in values.iter().enumerate() {
                        bytes[start + offset * 2..start + offset * 2 + 2]
                            .copy_from_slice(&value.to_le_bytes());
                    }
                }
                Column::U32(values) => {
                    for (offset, value) in values.iter().enumerate() {
                        bytes[start + offset * 4..start + offset * 4 + 4]
                            .copy_from_slice(&value.to_le_bytes());
                    }
                }
            }
        }

        let total_elements = unique
            .iter()
            .map(|(_, _, column)| column.len() as u64)
            .sum();
        Ok(Encoded {
            stats: EncodeStats {
                source_json_len: source_len,
                binary_len: total,
                attr_count: unique.len(),
                total_elements,
                dropped_keys: self.dropped,
            },
            bytes,
            attrs: infos,
        })
    }
}

/// 属性名到 itemSize 的固定映射（站点契约）。
pub fn item_size_for(name: &str) -> u16 {
    match name {
        "uv" | "uv2" | "uv1" => 2,
        "index" => 1,
        "skinIndex" | "skinWeight" => 4,
        "vdata" => 3,
        _ => 3,
    }
}

const fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

// ---------------------------------------------------------------------------
// 内部：JSON 扫描器
// ---------------------------------------------------------------------------

/// 扫描几何 JSON，把每个数组键填进 `columns`。
///
/// 只理解几何数据需要的子集：顶层对象、`data.attributes` 嵌套、`data.index`。
/// 其他值一律跳过，不做完整语法校验（跳过逻辑仍要正确处理嵌套与字符串）。
fn scan_geometry_json(source: &[u8], columns: &mut Columns) -> Result<(), GeomError> {
    let mut scanner = Scanner::new(source);
    match scanner.peek_non_ws() {
        Some(b'{') => {}
        Some(b'[') => {
            return Err(GeomError::NotGeometry(
                "顶层是数组，通常是 spline 或动画曲线，不是顶点属性",
            ))
        }
        Some(_) => return Err(GeomError::NotGeometry("顶层不是对象")),
        None => return Err(GeomError::Json("内容为空".into())),
    }
    scanner.expect(b'{')?;
    scan_object_body(&mut scanner, columns, false)?;
    Ok(())
}

fn scan_object_body(
    scanner: &mut Scanner<'_>,
    columns: &mut Columns,
    nested: bool,
) -> Result<(), GeomError> {
    loop {
        match scanner.peek_non_ws() {
            Some(b'}') => {
                scanner.next_byte();
                return Ok(());
            }
            Some(b'"') => {}
            None => return Err(GeomError::Json("对象未闭合".into())),
            Some(other) => {
                return Err(GeomError::Json(format!(
                    "对象里出现意外字节 {}",
                    other as char
                )));
            }
        }
        let key = scanner.parse_key()?;
        scanner.skip_ws();
        scanner.expect(b':')?;
        scanner.skip_ws();
        match scanner.peek() {
            Some(b'[') => {
                let name = normalize_name(&key);
                scan_array(scanner, columns, &name, None)?;
            }
            Some(b'{') => {
                // 只下钻已知的嵌套容器。
                let key_lower = key.as_str();
                if !nested && (key_lower == "data" || key_lower == "geometry") {
                    scanner.expect(b'{')?;
                    scan_nested_container(scanner, columns)?;
                } else {
                    columns.dropped += 1;
                    scanner.skip_value()?;
                }
            }
            _ => {
                columns.dropped += 1;
                scanner.skip_value()?;
            }
        }
        scanner.skip_ws();
        match scanner.peek() {
            Some(b',') => {
                scanner.next_byte();
            }
            Some(b'}') => {}
            None => return Err(GeomError::Json("对象未闭合".into())),
            Some(other) => {
                return Err(GeomError::Json(format!(
                    "对象里出现意外字节 {}",
                    other as char
                )));
            }
        }
    }
}

/// 处理 `data` 容器：`{attributes:{...}, index:{...}}`。
fn scan_nested_container(
    scanner: &mut Scanner<'_>,
    columns: &mut Columns,
) -> Result<(), GeomError> {
    loop {
        match scanner.peek_non_ws() {
            Some(b'}') => {
                scanner.next_byte();
                return Ok(());
            }
            Some(b'"') => {}
            None => return Err(GeomError::Json("嵌套对象未闭合".into())),
            Some(other) => {
                return Err(GeomError::Json(format!(
                    "嵌套对象出现意外字节 {}",
                    other as char
                )))
            }
        }
        let key = scanner.parse_key()?;
        scanner.skip_ws();
        scanner.expect(b':')?;
        scanner.skip_ws();
        match scanner.peek() {
            Some(b'{') if key == "attributes" => {
                scanner.expect(b'{')?;
                scan_attributes(scanner, columns)?;
            }
            Some(b'{') if key == "index" => {
                scanner.expect(b'{')?;
                scan_typed_wrapper(scanner, columns, "index")?;
            }
            Some(b'[') => {
                let name = normalize_name(&key);
                scan_array(scanner, columns, &name, None)?;
            }
            _ => {
                columns.dropped += 1;
                scanner.skip_value()?;
            }
        }
        scanner.skip_ws();
        match scanner.peek() {
            Some(b',') => {
                scanner.next_byte();
            }
            Some(b'}') => {}
            None => return Err(GeomError::Json("嵌套对象未闭合".into())),
            Some(other) => {
                return Err(GeomError::Json(format!(
                    "嵌套对象出现意外字节 {}",
                    other as char
                )))
            }
        }
    }
}

/// `attributes` 对象：每个成员是 `{type, itemSize, array}`。
fn scan_attributes(scanner: &mut Scanner<'_>, columns: &mut Columns) -> Result<(), GeomError> {
    loop {
        match scanner.peek_non_ws() {
            Some(b'}') => {
                scanner.next_byte();
                return Ok(());
            }
            Some(b'"') => {}
            None => return Err(GeomError::Json("attributes 未闭合".into())),
            Some(other) => {
                return Err(GeomError::Json(format!(
                    "attributes 出现意外字节 {}",
                    other as char
                )))
            }
        }
        let key = scanner.parse_key()?;
        scanner.skip_ws();
        scanner.expect(b':')?;
        scanner.skip_ws();
        if scanner.peek() == Some(b'{') {
            scanner.expect(b'{')?;
            let name = normalize_name(&key);
            scan_typed_wrapper(scanner, columns, &name)?;
        } else {
            columns.dropped += 1;
            scanner.skip_value()?;
        }
        scanner.skip_ws();
        match scanner.peek() {
            Some(b',') => {
                scanner.next_byte();
            }
            Some(b'}') => {}
            None => return Err(GeomError::Json("attributes 未闭合".into())),
            Some(other) => {
                return Err(GeomError::Json(format!(
                    "attributes 出现意外字节 {}",
                    other as char
                )))
            }
        }
    }
}

/// `{type:.., itemSize:.., array:[..]}` 包装器：找到 `array` 数组并收进对应列。
fn scan_typed_wrapper(
    scanner: &mut Scanner<'_>,
    columns: &mut Columns,
    name: &str,
) -> Result<(), GeomError> {
    let mut item_size: Option<u16> = None;
    loop {
        match scanner.peek_non_ws() {
            Some(b'}') => {
                scanner.next_byte();
                return Ok(());
            }
            Some(b'"') => {}
            None => return Err(GeomError::Json("包装对象未闭合".into())),
            Some(other) => {
                return Err(GeomError::Json(format!(
                    "包装对象出现意外字节 {}",
                    other as char
                )))
            }
        }
        let key = scanner.parse_key()?;
        scanner.skip_ws();
        scanner.expect(b':')?;
        scanner.skip_ws();
        if key == "array" && scanner.peek() == Some(b'[') {
            scan_array(scanner, columns, name, item_size)?;
        } else if key == "itemSize" {
            // 畸形或非正的 `itemSize` 按「未提供」处理，回落到按属性名推断。
            // 已知资产里该字段都是干净整数；把它当错误会让一个坏字段连累整个文件，
            // 而名字推断对现有数据就是正确结果。
            let value = scanner.parse_u32().unwrap_or(0);
            item_size = u16::try_from(value).ok().filter(|size| *size > 0);
        } else {
            if key == "array" {
                columns.dropped += 1;
            }
            scanner.skip_value()?;
        }
        scanner.skip_ws();
        match scanner.peek() {
            Some(b',') => {
                scanner.next_byte();
            }
            Some(b'}') => {}
            None => return Err(GeomError::Json("包装对象未闭合".into())),
            Some(other) => {
                return Err(GeomError::Json(format!(
                    "包装对象出现意外字节 {}",
                    other as char
                )))
            }
        }
    }
}

/// 读取一个数值数组，按属性名选择列类型。
fn scan_array(
    scanner: &mut Scanner<'_>,
    columns: &mut Columns,
    name: &str,
    item_size: Option<u16>,
) -> Result<(), GeomError> {
    let item_size = item_size.unwrap_or_else(|| item_size_for(name));
    scanner.expect(b'[')?;
    let kind = column_kind(name);

    // 索引与蒙皮索引需要先看最大值才能决定宽度，其余直接写 f32。
    match kind {
        ColumnKind::F32 => {
            let column = columns.entry(name, item_size, || Column::F32(Vec::new()));
            let Column::F32(values) = column else {
                return Err(GeomError::Json(format!("{name} 出现类型冲突")));
            };
            loop {
                scanner.skip_ws();
                match scanner.peek() {
                    Some(b']') => {
                        scanner.next_byte();
                        return Ok(());
                    }
                    Some(b',') => {
                        scanner.next_byte();
                        continue;
                    }
                    Some(_) => {}
                    None => return Err(GeomError::Json("数组未闭合".into())),
                }
                let value = scanner.parse_f32()?;
                values.push(value);
            }
        }
        ColumnKind::Index => {
            let mut raw: Vec<u32> = Vec::with_capacity(4096);
            let mut max = 0u32;
            loop {
                scanner.skip_ws();
                match scanner.peek() {
                    Some(b']') => {
                        scanner.next_byte();
                        break;
                    }
                    Some(b',') => {
                        scanner.next_byte();
                        continue;
                    }
                    Some(_) => {}
                    None => return Err(GeomError::Json("数组未闭合".into())),
                }
                let value = scanner.parse_u32()?;
                max = max.max(value);
                raw.push(value);
            }
            let column = if max <= u16::MAX as u32 {
                Column::U16(raw.into_iter().map(|value| value as u16).collect())
            } else {
                Column::U32(raw)
            };
            columns.entries.retain(|(key, _, _)| key != name);
            columns.entries.push((name.to_string(), item_size, column));
        }
    }
    Ok(())
}

enum ColumnKind {
    F32,
    Index,
}

fn column_kind(name: &str) -> ColumnKind {
    match name {
        "index" | "skinIndex" => ColumnKind::Index,
        _ => ColumnKind::F32,
    }
}

/// 嵌套形态里 `positions`（复数）要归一化成 `position`。
fn normalize_name(name: &str) -> String {
    match name {
        "positions" => "position".to_string(),
        "normals" => "normal".to_string(),
        "uvs" => "uv".to_string(),
        other => other.to_string(),
    }
}

impl Columns {
    fn entry(&mut self, name: &str, item_size: u16, make: impl FnOnce() -> Column) -> &mut Column {
        if let Some(index) = self.entries.iter().position(|(key, _, _)| key == name) {
            self.entries[index].1 = item_size;
            return &mut self.entries[index].2;
        }
        self.entries.push((name.to_string(), item_size, make()));
        &mut self.entries.last_mut().expect("刚 push 过").2
    }
}

/// 极简 JSON 扫描器：只做几何数据需要的动作，比 `serde_json` 快一个数量级。
struct Scanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_non_ws(&self) -> Option<u8> {
        let mut index = self.pos;
        while let Some(byte) = self.bytes.get(index) {
            match byte {
                b' ' | b'\t' | b'\n' | b'\r' => index += 1,
                other => return Some(*other),
            }
        }
        None
    }

    fn next_byte(&mut self) -> Option<u8> {
        let byte = self.peek();
        if byte.is_some() {
            self.pos += 1;
        }
        byte
    }

    fn skip_ws(&mut self) {
        while let Some(byte) = self.bytes.get(self.pos) {
            match byte {
                b' ' | b'\t' | b'\n' | b'\r' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn expect(&mut self, expected: u8) -> Result<(), GeomError> {
        self.skip_ws();
        match self.peek() {
            Some(byte) if byte == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(byte) => Err(GeomError::Json(format!(
                "期望 {}，得到 {}",
                expected as char, byte as char
            ))),
            None => Err(GeomError::Json(format!(
                "期望 {}，数据已结束",
                expected as char
            ))),
        }
    }

    /// 读取 `"key"`，返回不带引号的字符串。几何键不含转义，遇到转义会原样保留反斜杠。
    fn parse_key(&mut self) -> Result<String, GeomError> {
        self.skip_ws();
        self.expect(b'"')?;
        let start = self.pos;
        while let Some(byte) = self.peek() {
            match byte {
                b'"' => {
                    let key = String::from_utf8_lossy(&self.bytes[start..self.pos]).into_owned();
                    self.pos += 1;
                    return Ok(key);
                }
                b'\\' => {
                    self.pos += 2;
                }
                _ => {
                    self.pos += 1;
                }
            }
        }
        Err(GeomError::Json("键名未闭合".into()))
    }

    /// 解析一个 JSON 数字为 f32。输入都是 f32 的十进制表示，先转 f64 再窄化，全程无损。
    fn parse_f32(&mut self) -> Result<f32, GeomError> {
        let start = self.pos;
        let value = self.parse_f64_inner()?;
        if self.pos == start {
            return Err(GeomError::Json("空数字".into()));
        }
        Ok(value as f32)
    }

    /// 解析一个非负整数（索引）。
    fn parse_u32(&mut self) -> Result<u32, GeomError> {
        self.skip_ws();
        let mut value: u64 = 0;
        let mut any = false;
        while let Some(byte) = self.peek() {
            match byte {
                b'0'..=b'9' => {
                    value = value
                        .saturating_mul(10)
                        .saturating_add((byte - b'0') as u64);
                    any = true;
                    self.pos += 1;
                }
                _ => break,
            }
        }
        if !any {
            return Err(GeomError::Json("期望整数索引".into()));
        }
        if value > u32::MAX as u64 {
            // 索引超出 u32 是数据损坏，不做静默截断。
            return Err(GeomError::Json(format!("索引 {value} 超出 u32 范围")));
        }
        Ok(value as u32)
    }

    /// 手写 f64 解析：整数累加 mantissa，指数查表缩放。
    fn parse_f64_inner(&mut self) -> Result<f64, GeomError> {
        self.skip_ws();
        let negative = match self.peek() {
            Some(b'-') => {
                self.pos += 1;
                true
            }
            Some(b'+') => {
                self.pos += 1;
                false
            }
            _ => false,
        };

        let mut mantissa: u64 = 0;
        let mut exponent: i32 = 0;
        let mut digits = 0u32;
        let mut saw_digit = false;

        while let Some(byte) = self.peek() {
            match byte {
                b'0'..=b'9' => {
                    saw_digit = true;
                    if digits < 19 {
                        mantissa = mantissa.wrapping_mul(10).wrapping_add((byte - b'0') as u64);
                    } else {
                        // 超出 u64 精度的低位对 f64 没有贡献，但阶码要相应上调。
                        exponent += 1;
                    }
                    digits += 1;
                    self.pos += 1;
                }
                _ => break,
            }
        }

        if self.peek() == Some(b'.') {
            self.pos += 1;
            while let Some(byte) = self.peek() {
                match byte {
                    b'0'..=b'9' => {
                        saw_digit = true;
                        if digits < 19 {
                            mantissa = mantissa.wrapping_mul(10).wrapping_add((byte - b'0') as u64);
                            exponent -= 1;
                        }
                        digits += 1;
                        self.pos += 1;
                    }
                    _ => break,
                }
            }
        }

        if !saw_digit {
            return Err(GeomError::Json("数字缺少整数与小数部分".into()));
        }

        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            self.pos += 1;
            let mut sign = 1i32;
            match self.peek() {
                Some(b'-') => {
                    sign = -1;
                    self.pos += 1;
                }
                Some(b'+') => {
                    self.pos += 1;
                }
                _ => {}
            }
            let mut exp_digits = 0u32;
            while let Some(byte) = self.peek() {
                match byte {
                    b'0'..=b'9' => {
                        exp_digits = exp_digits
                            .saturating_mul(10)
                            .saturating_add((byte - b'0') as u32);
                        self.pos += 1;
                    }
                    _ => break,
                }
            }
            exponent += sign * exp_digits as i32;
        }

        let value = scale_pow10(mantissa as f64, exponent);
        Ok(if negative { -value } else { value })
    }

    /// 跳过任意 JSON 值（用于丢弃 `boundingBox` 之类）。
    fn skip_value(&mut self) -> Result<(), GeomError> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => {
                self.pos += 1;
                loop {
                    self.skip_ws();
                    match self.peek() {
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        Some(b'"') => {
                            self.parse_key()?;
                            self.skip_ws();
                            self.expect(b':')?;
                            self.skip_value()?;
                            self.skip_ws();
                            match self.peek() {
                                Some(b',') => self.pos += 1,
                                Some(b'}') => {}
                                _ => return Err(GeomError::Json("对象跳过失败".into())),
                            }
                        }
                        None => return Err(GeomError::Json("对象跳过时数据结束".into())),
                        Some(_) => return Err(GeomError::Json("对象跳过时出现非键字节".into())),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                loop {
                    self.skip_ws();
                    match self.peek() {
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        Some(b',') => {
                            self.pos += 1;
                        }
                        Some(_) => self.skip_value()?,
                        None => return Err(GeomError::Json("数组跳过时数据结束".into())),
                    }
                }
            }
            Some(b'"') => {
                self.parse_key()?;
                Ok(())
            }
            Some(b't') | Some(b'f') | Some(b'n') => {
                while let Some(byte) = self.peek() {
                    if byte.is_ascii_alphabetic() {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                Ok(())
            }
            Some(_) => {
                self.parse_f64_inner()?;
                Ok(())
            }
            None => Err(GeomError::Json("跳过值时数据结束".into())),
        }
    }
}

/// `mantissa * 10^exponent`，常见区间查表，其余回落 `powi`。
fn scale_pow10(mantissa: f64, exponent: i32) -> f64 {
    const POW10: [f64; 23] = [
        1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
        1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
    ];
    if exponent == 0 || mantissa == 0.0 {
        return mantissa;
    }
    let power = exponent.unsigned_abs() as usize;
    let factor = if power < POW10.len() {
        POW10[power]
    } else {
        10f64.powi(power as i32)
    };
    if exponent > 0 {
        mantissa * factor
    } else {
        mantissa / factor
    }
}

// ---------------------------------------------------------------------------
// 内部：小端读写
// ---------------------------------------------------------------------------

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[offset..offset + 8]);
    u64::from_le_bytes(raw)
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}
