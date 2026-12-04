//! 用站点真实资产做往返测试：这是唯一有意义的正确性证据。
//!
//! 每张断言都对应 `rust/docs/rgeom-format.md` 的一条契约。资产目录由
//! `RHINE_GEOMETRY_DIR` 指定，缺省时从 crate 向上找到 `public/assets/geometry`；
//! 找不到就跳过（`cargo test` 在没有资产的机器上不该失败）。

use std::path::{Path, PathBuf};

use rhine_geom::{decode_view, encode_json, item_size_for, ElemType, GeomError, MAGIC, VERSION};

/// 定位资产目录：优先环境变量，否则向上搜索仓库。
fn geometry_root() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("RHINE_GEOMETRY_DIR") {
        let path = PathBuf::from(dir);
        if path.is_dir() {
            return Some(path);
        }
    }
    let mut current = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        let candidate = current.join("public/assets/geometry");
        if candidate.is_dir() {
            return Some(candidate);
        }
        if !current.pop() {
            return None;
        }
    }
}

fn collect_json(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect_json(&path, out),
            Ok(kind)
                if kind.is_file()
                    && path.extension().and_then(|ext| ext.to_str()) == Some("json") =>
            {
                out.push(path)
            }
            _ => {}
        }
    }
}

/// 用 serde_json 独立解析一遍，作为「真值」与手写扫描器对照。
///
/// 这个测试的意义：手写扫描器为了速度牺牲了 JSON 通用性。只要它与
/// serde_json 在全部真实资产上逐位一致，就证明那条快速路径在真实数据上是正确的。
fn reference_columns(source: &[u8]) -> std::collections::BTreeMap<String, RefColumn> {
    let value: serde_json::Value =
        serde_json::from_slice(source).expect("serde_json 应能解析真实资产");
    let mut out = std::collections::BTreeMap::new();
    collect_reference(&value, &mut out);
    out
}

enum RefColumn {
    F32(Vec<f32>),
    U16(Vec<u16>),
    U32(Vec<u32>),
}

fn collect_reference(
    value: &serde_json::Value,
    out: &mut std::collections::BTreeMap<String, RefColumn>,
) {
    let Some(map) = value.as_object() else {
        return;
    };
    for (key, entry) in map {
        match entry {
            serde_json::Value::Array(values) => {
                let name = normalize(key);
                if values.iter().all(|item| item.is_number()) {
                    if matches!(name.as_str(), "index" | "skinIndex") {
                        let raw: Vec<u32> = values
                            .iter()
                            .map(|item| item.as_u64().expect("索引必须是整数") as u32)
                            .collect();
                        let max = raw.iter().copied().max().unwrap_or(0);
                        if max <= u16::MAX as u32 {
                            out.insert(
                                name,
                                RefColumn::U16(raw.iter().map(|value| *value as u16).collect()),
                            );
                        } else {
                            out.insert(name, RefColumn::U32(raw));
                        }
                    } else {
                        out.insert(
                            name,
                            RefColumn::F32(
                                values
                                    .iter()
                                    .map(|item| item.as_f64().unwrap() as f32)
                                    .collect(),
                            ),
                        );
                    }
                }
            }
            serde_json::Value::Object(inner) => {
                if key == "data" || key == "geometry" {
                    collect_reference(entry, out);
                    if let Some(attributes) =
                        inner.get("attributes").and_then(|value| value.as_object())
                    {
                        for (name, attribute) in attributes {
                            if let Some(array) =
                                attribute.get("array").and_then(|value| value.as_array())
                            {
                                let name = normalize(name);
                                out.insert(
                                    name.clone(),
                                    RefColumn::F32(
                                        array
                                            .iter()
                                            .map(|item| item.as_f64().unwrap() as f32)
                                            .collect(),
                                    ),
                                );
                            }
                        }
                    }
                    if let Some(index) = inner
                        .get("index")
                        .and_then(|value| value.get("array"))
                        .and_then(|value| value.as_array())
                    {
                        let raw: Vec<u32> = index
                            .iter()
                            .map(|item| item.as_u64().unwrap() as u32)
                            .collect();
                        let max = raw.iter().copied().max().unwrap_or(0);
                        if max <= u16::MAX as u32 {
                            out.insert(
                                "index".into(),
                                RefColumn::U16(raw.iter().map(|value| *value as u16).collect()),
                            );
                        } else {
                            out.insert("index".into(), RefColumn::U32(raw));
                        }
                    }
                } else if key == "attributes" {
                    for (name, attribute) in inner {
                        if let Some(array) =
                            attribute.get("array").and_then(|value| value.as_array())
                        {
                            out.insert(
                                normalize(name),
                                RefColumn::F32(
                                    array
                                        .iter()
                                        .map(|item| item.as_f64().unwrap() as f32)
                                        .collect(),
                                ),
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn normalize(name: &str) -> String {
    match name {
        "positions" => "position".into(),
        "normals" => "normal".into(),
        "uvs" => "uv".into(),
        other => other.into(),
    }
}

#[test]
fn magic_and_version_are_stable() {
    assert_eq!(MAGIC, b"RGEOM2\r\n");
    assert_eq!(VERSION, 2);
}

#[test]
fn every_real_asset_round_trips_bit_exactly() {
    let Some(root) = geometry_root() else {
        eprintln!("跳过：找不到 public/assets/geometry");
        return;
    };
    let mut files = Vec::new();
    collect_json(&root, &mut files);
    files.sort();
    assert!(files.len() >= 60, "资产数量异常：{}", files.len());
    let mut non_geometry = 0usize;

    for file in &files {
        let source =
            std::fs::read(file).unwrap_or_else(|error| panic!("{}: {error}", file.display()));
        let encoded = match encode_json(&source) {
            Ok(encoded) => encoded,
            // 顶层数组是 spline 曲线，不是 BufferGeometry；必须被显式拒绝而不是产出错数据。
            Err(GeomError::NotGeometry(_)) => {
                non_geometry += 1;
                continue;
            }
            Err(error) => panic!("{}: {error}", file.display()),
        };
        let view = decode_view(&encoded.bytes)
            .unwrap_or_else(|error| panic!("{}: {error}", file.display()));
        let reference = reference_columns(&source);

        assert_eq!(
            view.attrs().len(),
            reference.len(),
            "{} 属性数不匹配：{:?} vs {:?}",
            file.display(),
            view.attrs()
                .iter()
                .map(|entry| entry.name())
                .collect::<Vec<_>>(),
            reference.keys().collect::<Vec<_>>()
        );

        for (name, expected) in &reference {
            let info = view
                .attr(name)
                .unwrap_or_else(|| panic!("{} 缺少属性 {name}", file.display()));
            assert_eq!(
                info.item_size,
                item_size_for(name),
                "{} {name} itemSize",
                file.display()
            );
            match expected {
                RefColumn::F32(values) => {
                    assert_eq!(info.ty, ElemType::F32, "{} {name} 类型", file.display());
                    let actual = view.as_f32(name).expect("f32 视图");
                    assert_eq!(
                        actual.len(),
                        values.len(),
                        "{} {name} 元素数",
                        file.display()
                    );
                    for (index, (left, right)) in actual.iter().zip(values).enumerate() {
                        assert_eq!(
                            left.to_bits(),
                            right.to_bits(),
                            "{} {name}[{index}]：{left} vs {right}",
                            file.display()
                        );
                    }
                }
                RefColumn::U16(values) => {
                    assert_eq!(info.ty, ElemType::U16, "{} {name} 类型", file.display());
                    let actual = view.as_u16(name).expect("u16 视图");
                    assert_eq!(actual, values.as_slice(), "{} {name}", file.display());
                }
                RefColumn::U32(values) => {
                    assert_eq!(info.ty, ElemType::U32, "{} {name} 类型", file.display());
                    let actual = view.as_u32(name).expect("u32 视图");
                    assert_eq!(actual, values.as_slice(), "{} {name}", file.display());
                }
            }
        }
    }
    assert_eq!(non_geometry, 9, "顶层数组的 spline 资产应有 9 个");
    eprintln!(
        "{} 个 BufferGeometry 资产逐位往返一致，{non_geometry} 个 spline 资产被正确拒绝",
        files.len() - non_geometry
    );
}

#[test]
fn decode_returns_slices_into_the_input_buffer() {
    let Some(root) = geometry_root() else {
        return;
    };
    let source = std::fs::read(root.join("daily/monogram-home.json")).expect("读资产");
    let encoded = encode_json(&source).expect("编码");
    let view = decode_view(&encoded.bytes).expect("解码");
    let buffer_start = encoded.bytes.as_ptr() as usize;
    let buffer_end = buffer_start + encoded.bytes.len();

    for info in view.attrs() {
        let name = info.name();
        let (offset, width) = match info.ty {
            ElemType::F32 => {
                let slice = view.as_f32(name).expect("f32");
                (slice.as_ptr() as usize, std::mem::size_of_val(slice))
            }
            ElemType::U16 => {
                let slice = view.as_u16(name).expect("u16");
                (slice.as_ptr() as usize, std::mem::size_of_val(slice))
            }
            ElemType::U32 => {
                let slice = view.as_u32(name).expect("u32");
                (slice.as_ptr() as usize, std::mem::size_of_val(slice))
            }
        };
        assert!(offset >= buffer_start, "{name} 起点在缓冲区之外");
        assert!(offset + width <= buffer_end, "{name} 终点在缓冲区之外");
        assert_eq!(
            offset,
            buffer_start + info.offset as usize,
            "{name} 偏移应与表头一致"
        );
    }
}

#[test]
fn payload_offsets_are_four_byte_aligned() {
    let Some(root) = geometry_root() else {
        return;
    };
    let mut files = Vec::new();
    collect_json(&root, &mut files);
    for file in &files {
        let source = std::fs::read(file).expect("读资产");
        let encoded = match encode_json(&source) {
            Ok(encoded) => encoded,
            Err(GeomError::NotGeometry(_)) => continue,
            Err(error) => panic!("{}: {error}", file.display()),
        };
        let table_end = 32 + encoded.attrs.len() * 32;
        for info in &encoded.attrs {
            assert_eq!(
                info.offset % 4,
                0,
                "{} 的 {} 偏移 {} 未对齐",
                file.display(),
                info.name(),
                info.offset
            );
            assert!(
                info.offset as usize >= table_end,
                "{} 的 {} 偏移落进了表头",
                file.display(),
                info.name()
            );
        }
        let payload = u64::from_le_bytes(encoded.bytes[24..32].try_into().unwrap());
        assert_eq!(
            payload % 8,
            0,
            "{} 负载起点 {payload} 未按 8 字节对齐",
            file.display()
        );
    }
}

#[test]
fn tree_json_encodes_below_thirty_five_percent() {
    let Some(root) = geometry_root() else {
        return;
    };
    let source = std::fs::read(root.join("tree_room/tree.json")).expect("读 tree.json");
    let encoded = encode_json(&source).expect("编码");
    let ratio = encoded.bytes.len() as f64 / source.len() as f64;
    assert!(
        ratio < 0.35,
        "tree.json 二进制体积比 {:.1}% 未达目标",
        ratio * 100.0
    );
    eprintln!(
        "tree.json：{} 字节 JSON → {} 字节 RGEOM（{:.1}%），{} 个属性",
        source.len(),
        encoded.bytes.len(),
        ratio * 100.0,
        encoded.attrs.len()
    );
}

#[test]
fn truncated_input_is_rejected() {
    let Some(root) = geometry_root() else {
        return;
    };
    let source = std::fs::read(root.join("home/jellyfish.json")).expect("读资产");
    let encoded = encode_json(&source).expect("编码");
    for cut in [8usize, 16, 31, 32, encoded.bytes.len() / 2] {
        let truncated = &encoded.bytes[..cut.min(encoded.bytes.len())];
        match decode_view(truncated) {
            Err(GeomError::Truncated { .. }) | Err(GeomError::OutOfBounds { .. }) => {}
            Ok(_) => panic!("截断到 {cut} 字节时应被拒绝，实际解析成功"),
            Err(other) => panic!("截断到 {cut} 字节时应报 Truncated/OutOfBounds，实际 {other:?}"),
        }
    }
}

#[test]
fn wrong_magic_is_rejected() {
    let mut bytes = vec![0u8; 64];
    bytes[..8].copy_from_slice(b"NOTGEOM!");
    bytes[8..12].copy_from_slice(&VERSION.to_le_bytes());
    assert!(matches!(decode_view(&bytes), Err(GeomError::BadMagic(_))));
}

#[test]
fn wrong_version_is_rejected() {
    let mut bytes = vec![0u8; 32];
    bytes[..8].copy_from_slice(MAGIC);
    bytes[8..12].copy_from_slice(&99u32.to_le_bytes());
    assert!(matches!(
        decode_view(&bytes),
        Err(GeomError::BadVersion(99))
    ));
}

#[test]
fn out_of_bounds_attribute_is_rejected() {
    let Some(root) = geometry_root() else {
        return;
    };
    let source = std::fs::read(root.join("home/jellyfish.json")).expect("读资产");
    let encoded = encode_json(&source).expect("编码");
    let mut broken = encoded.bytes.clone();
    // 第 0 个条目的 offset 改成远超文件长度。
    let huge = (broken.len() as u64 + 4096).to_le_bytes();
    broken[32 + 24..32 + 32].copy_from_slice(&huge);
    assert!(matches!(
        decode_view(&broken),
        Err(GeomError::OutOfBounds { .. })
    ));
}

#[test]
fn index_is_promoted_to_u32_only_when_needed() {
    // 手搓两份最小 JSON，验证 u16/u32 的判定与站点 `arrayNeedsUint32` 一致。
    let small = br#"{"position":[0,0,0,1,1,1],"index":[0,1,2]}"#;
    let encoded = encode_json(small).expect("编码小索引");
    let view = decode_view(&encoded.bytes).expect("解码");
    assert_eq!(view.attr("index").expect("index").ty, ElemType::U16);
    assert!(view.has_index());

    let mut large = String::from("{\"position\":[0,0,0,1,1,1],\"index\":[0,1,70000]}");
    let encoded = encode_json(large.as_bytes()).expect("编码大索引");
    let view = decode_view(&encoded.bytes).expect("解码");
    assert_eq!(view.attr("index").expect("index").ty, ElemType::U32);
    assert_eq!(view.as_u32("index").expect("u32"), &[0, 1, 70000]);

    large.clear();
    // 边界值 65535 仍用 u16。
    let encoded = encode_json(br#"{"index":[65535,1]}"#).expect("编码边界索引");
    let view = decode_view(&encoded.bytes).expect("解码");
    assert_eq!(view.attr("index").expect("index").ty, ElemType::U16);
    assert_eq!(view.as_u16("index").expect("u16"), &[65535, 1]);
}

#[test]
fn nested_geometry_json_is_flattened() {
    let nested = br#"{
        "metadata": {"type": "BufferGeometry"},
        "data": {
            "attributes": {
                "positions": {"type": "Float32Array", "itemSize": 3, "array": [0.5, -1.25, 2, 0, 1e-3, -0.0]},
                "normals": {"type": "Float32Array", "itemSize": 3, "array": [0, 0, 1, 0, 0, 1]}
            },
            "index": {"type": "Uint16Array", "array": [0, 1, 2]}
        }
    }"#;
    let encoded = encode_json(nested).expect("编码嵌套");
    let view = decode_view(&encoded.bytes).expect("解码");
    let names: Vec<&str> = view.attrs().iter().map(|entry| entry.name()).collect();
    assert_eq!(names, vec!["index", "normal", "position"]);
    assert_eq!(
        view.as_f32("position").expect("position"),
        &[0.5, -1.25, 2.0, 0.0, 0.001, -0.0]
    );
    assert_eq!(
        view.as_f32("position").expect("position")[5].to_bits(),
        (-0.0f32).to_bits()
    );
}

#[test]
fn exponent_notation_is_parsed_correctly() {
    let source = br#"{"position":[1e-7,-2.5E+3,3.0e0,1.7976931348623157e308,5e-324]}"#;
    let encoded = encode_json(source).expect("编码");
    let view = decode_view(&encoded.bytes).expect("解码");
    let values = view.as_f32("position").expect("position");
    let expected = [1e-7f32, -2500.0, 3.0, f32::INFINITY, 0.0];
    // 超大/超小值窄化到 f32 时按 IEEE 规则变成 inf/0，与 JSON.parse 一致。
    for (index, (actual, want)) in values.iter().zip(expected).enumerate() {
        assert_eq!(
            actual.to_bits(),
            want.to_bits(),
            "index {index}: {actual} vs {want}"
        );
    }
}

#[test]
fn non_array_keys_are_dropped_and_counted() {
    let source = br#"{"position":[0,0,0],"boundingBox":{"min":{"x":0},"max":{"x":1}},"userData":{"a":1},"_type":"BufferGeometry","custom":"x"}"#;
    let encoded = encode_json(source).expect("编码");
    assert_eq!(encoded.stats.attr_count, 1);
    assert_eq!(
        encoded.stats.dropped_keys, 4,
        "boundingBox/userData/_type/custom 都要计入丢弃"
    );
    let view = decode_view(&encoded.bytes).expect("解码");
    assert_eq!(view.attrs().len(), 1);
}

#[test]
fn name_too_long_is_rejected() {
    let source = br#"{"this_name_is_far_too_long_for_the_container":[1,2,3]}"#;
    assert!(matches!(
        encode_json(source),
        Err(GeomError::NameTooLong(_))
    ));
}

#[test]
fn malformed_json_is_rejected_without_panicking() {
    for source in [
        &b"{position: [1,2,3]}"[..],
        &b"{\"position\": [1,2,3"[..],
        &b"[]"[..],
        &b""[..],
        &b"{\"position\": [1,2,]"[..],
    ] {
        let result = encode_json(source);
        assert!(
            result.is_err(),
            "{} 应被拒绝",
            String::from_utf8_lossy(source)
        );
    }
}

#[test]
fn identical_input_produces_identical_bytes() {
    let Some(root) = geometry_root() else {
        return;
    };
    let source = std::fs::read(root.join("daily/monogram-home.json")).expect("读资产");
    let first = encode_json(&source).expect("编码");
    let second = encode_json(&source).expect("编码");
    assert_eq!(
        first.bytes, second.bytes,
        "编码必须是确定性的，否则 ETag 会漂移"
    );
}

#[test]
fn precompress_beats_raw_size() {
    let Some(root) = geometry_root() else {
        return;
    };
    let source = std::fs::read(root.join("home/jellyfish.json")).expect("读资产");
    let encoded = encode_json(&source).expect("编码");
    let compressed = rhine_geom::precompress(&encoded.bytes).expect("压缩");
    assert!(compressed.gzip_len < encoded.bytes.len());
    assert!(
        compressed.brotli_len < compressed.gzip_len,
        "brotli 应优于 gzip"
    );
    assert_eq!(compressed.gzip.len(), compressed.gzip_len);
    assert_eq!(compressed.brotli.len(), compressed.brotli_len);
    // gzip 魔数 1f 8b 是解压方验证字节流的最便宜手段。
    assert_eq!(&compressed.gzip[..2], &[0x1f, 0x8b]);
}
