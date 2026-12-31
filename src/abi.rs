//! 比较同一轮安装前后的普通 Java JAR。只忽略方法体，不忽略包级成员和编译期常量。
use cafebabe::{
    ParseOptions,
    attributes::{
        Annotation, AnnotationElementValue as Element, AttributeData as Attr, AttributeInfo,
    },
    constant_pool::LiteralConstant as Value,
    parse_class_with_options,
};
use std::{
    collections::HashSet,
    fs::File,
    io::{Cursor, Read},
    path::Path,
};
use zip::ZipArchive;

fn same_annotation(a: &Annotation, b: &Annotation) -> bool {
    a.type_descriptor == b.type_descriptor
        && a.elements.len() == b.elements.len()
        && a.elements
            .iter()
            .zip(&b.elements)
            .all(|(x, y)| x.name == y.name && same_element(&x.value, &y.value))
}

fn same_element(a: &Element, b: &Element) -> bool {
    use Element::*;
    match (a, b) {
        (ByteConstant(x), ByteConstant(y))
        | (CharConstant(x), CharConstant(y))
        | (IntConstant(x), IntConstant(y))
        | (ShortConstant(x), ShortConstant(y))
        | (BooleanConstant(x), BooleanConstant(y)) => x == y,
        (DoubleConstant(x), DoubleConstant(y)) => x.to_bits() == y.to_bits(),
        (FloatConstant(x), FloatConstant(y)) => x.to_bits() == y.to_bits(),
        (LongConstant(x), LongConstant(y)) => x == y,
        (StringConstant(x), StringConstant(y))
        | (ClassLiteral { class_name: x }, ClassLiteral { class_name: y }) => x == y,
        (
            EnumConstant {
                type_name: x,
                const_name: m,
            },
            EnumConstant {
                type_name: y,
                const_name: n,
            },
        ) => x == y && m == n,
        (AnnotationValue(x), AnnotationValue(y)) => same_annotation(x, y),
        (ArrayValue(x), ArrayValue(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(u, v)| same_element(u, v))
        }
        _ => false,
    }
}

fn same_annotations(a: &[Annotation], b: &[Annotation]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_annotation(x, y))
}

fn same_attributes(left: &[AttributeInfo], right: &[AttributeInfo]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| {
            a.name == b.name
                && match (&a.data, &b.data) {
                    (Attr::Code(_), Attr::Code(_))
                    | (Attr::BootstrapMethods(_), Attr::BootstrapMethods(_))
                    | (Attr::Synthetic, Attr::Synthetic)
                    | (Attr::Deprecated, Attr::Deprecated) => true,
                    (
                        Attr::EnclosingMethod {
                            class_name: xc,
                            method: xm,
                        },
                        Attr::EnclosingMethod {
                            class_name: yc,
                            method: ym,
                        },
                    ) => {
                        xc == yc
                            && xm.as_ref().map(|m| (&m.name, &m.descriptor))
                                == ym.as_ref().map(|m| (&m.name, &m.descriptor))
                    }
                    (Attr::SourceFile(x), Attr::SourceFile(y))
                    | (Attr::Signature(x), Attr::Signature(y)) => x == y,
                    (Attr::Exceptions(x), Attr::Exceptions(y)) => x == y,
                    (Attr::MethodParameters(x), Attr::MethodParameters(y)) => {
                        x.len() == y.len()
                            && x.iter()
                                .zip(y)
                                .all(|(p, q)| p.name == q.name && p.access_flags == q.access_flags)
                    }
                    (Attr::ConstantValue(x), Attr::ConstantValue(y)) => match (x, y) {
                        (Value::Integer(a), Value::Integer(b)) => a == b,
                        (Value::Long(a), Value::Long(b)) => a == b,
                        (Value::Float(a), Value::Float(b)) => a.to_bits() == b.to_bits(),
                        (Value::Double(a), Value::Double(b)) => a.to_bits() == b.to_bits(),
                        (Value::String(a), Value::String(b)) => a == b,
                        (Value::StringBytes(a), Value::StringBytes(b)) => a == b,
                        _ => false,
                    },
                    (Attr::RuntimeVisibleAnnotations(x), Attr::RuntimeVisibleAnnotations(y))
                    | (
                        Attr::RuntimeInvisibleAnnotations(x),
                        Attr::RuntimeInvisibleAnnotations(y),
                    ) => same_annotations(x, y),
                    (
                        Attr::RuntimeVisibleParameterAnnotations(x),
                        Attr::RuntimeVisibleParameterAnnotations(y),
                    )
                    | (
                        Attr::RuntimeInvisibleParameterAnnotations(x),
                        Attr::RuntimeInvisibleParameterAnnotations(y),
                    ) => {
                        x.len() == y.len()
                            && x.iter()
                                .zip(y)
                                .all(|(p, q)| same_annotations(&p.annotations, &q.annotations))
                    }
                    (Attr::AnnotationDefault(x), Attr::AnnotationDefault(y)) => same_element(x, y),
                    (Attr::InnerClasses(x), Attr::InnerClasses(y)) => {
                        x.len() == y.len()
                            && x.iter().zip(y).all(|(p, q)| {
                                p.inner_class_info == q.inner_class_info
                                    && p.outer_class_info == q.outer_class_info
                                    && p.inner_name == q.inner_name
                                    && p.access_flags == q.access_flags
                            })
                    }
                    (Attr::NestHost(x), Attr::NestHost(y)) => x == y,
                    (Attr::NestMembers(x), Attr::NestMembers(y)) => x == y,
                    // 记录类、类型注解等尚未确认的属性仍交给原有构建流程。
                    _ => false,
                }
        })
}

fn same_class(left: &[u8], right: &[u8]) -> bool {
    let mut options = ParseOptions::default();
    options.parse_bytecode(false);
    let (Ok(a), Ok(b)) = (
        parse_class_with_options(left, &options),
        parse_class_with_options(right, &options),
    ) else {
        return false;
    };
    a.major_version == b.major_version
        && a.minor_version == b.minor_version
        && a.access_flags == b.access_flags
        && a.this_class == b.this_class
        && a.super_class == b.super_class
        && a.interfaces == b.interfaces
        && same_attributes(&a.attributes, &b.attributes)
        && a.fields.len() == b.fields.len()
        && a.fields.iter().zip(&b.fields).all(|(x, y)| {
            x.name == y.name
                && x.descriptor == y.descriptor
                && x.access_flags == y.access_flags
                && same_attributes(&x.attributes, &y.attributes)
        })
        && a.methods.len() == b.methods.len()
        && a.methods.iter().zip(&b.methods).all(|(x, y)| {
            x.name == y.name
                && x.descriptor == y.descriptor
                && x.access_flags == y.access_flags
                && same_attributes(&x.attributes, &y.attributes)
        })
}

pub(crate) const MAX_JAR: u64 = 16 * 1024 * 1024;

pub(crate) fn snapshot(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= limit).then_some(bytes)
}

fn entry(mut file: impl Read, budget: &mut u64) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let limit = (*budget).min(4 * 1024 * 1024);
    file.by_ref().take(limit + 1).read_to_end(&mut data).ok()?;
    if data.len() as u64 > limit {
        return None;
    }
    *budget -= data.len() as u64;
    Some(data)
}

// 只忽略主清单的构建时间，保留分节、类路径、版本及签名等所有其余信息。
fn same_manifest(a: &[u8], b: &[u8]) -> bool {
    fn parts(bytes: &[u8]) -> Option<(&str, &str)> {
        let text = std::str::from_utf8(bytes).ok()?;
        let (before, tail) = text.split_once("\nBuild-Time: ")?;
        let (time, after) = tail.split_once('\n')?;
        if before.lines().any(|l| l.is_empty())
            || before.ends_with('\n')
            || before.ends_with("\n\r")
            || after.starts_with(' ')
            || time.len() > 64
            || time.trim().is_empty()
            || !time
                .trim_end()
                .bytes()
                .all(|b| b.is_ascii_digit() || b"- :.+TZ".contains(&b))
        {
            return None;
        }
        Some((before, after))
    }
    parts(a).is_some_and(|p| Some(p) == parts(b))
}

// maven-jar-plugin <= 3.1（Maven 3.6 默认绑定 2.4）会在 pom.properties 写入构建时间戳注释行。
fn same_pom_properties(a: &[u8], b: &[u8]) -> bool {
    fn entries(bytes: &[u8]) -> Option<Vec<&str>> {
        let text = std::str::from_utf8(bytes).ok()?;
        let lines: Vec<_> = text
            .lines()
            .map(|l| l.trim_end_matches('\r'))
            .filter(|l| {
                let trimmed = l.trim_start();
                !trimmed.is_empty() && !trimmed.starts_with('#')
            })
            .collect();
        (!lines.is_empty()).then_some(lines)
    }
    entries(a).is_some_and(|lines| Some(lines) == entries(b))
}

pub(crate) fn compatible(before: &[u8], after: &[u8]) -> Option<()> {
    let mut old = ZipArchive::new(Cursor::new(before)).ok()?;
    let mut new = ZipArchive::new(Cursor::new(after)).ok()?;
    if old.len() != new.len() || old.len() > 20_000 {
        return None;
    }
    let mut budget = 128 * 1024 * 1024;
    let mut changed_class = false;
    let mut seen = HashSet::with_capacity(old.len());
    for i in 0..old.len() {
        let a = old.by_index(i).ok()?;
        let name = std::str::from_utf8(a.name_raw()).ok()?;
        if !seen.insert(name.to_owned()) {
            return None;
        }
        let b = new.by_name(name).ok()?;
        if b.name_raw() != a.name_raw()
            || name.starts_with("META-INF/versions/")
            || name == "META-INF/services/javax.annotation.processing.Processor"
            || name.ends_with(".kotlin_module")
        {
            return None;
        }
        let class = name.ends_with(".class");
        let manifest = name == "META-INF/MANIFEST.MF";
        let pom_props = name.starts_with("META-INF/maven/") && name.ends_with("/pom.properties");
        let x = entry(a, &mut budget)?;
        let y = entry(b, &mut budget)?;
        if x != y {
            if (manifest && same_manifest(&x, &y)) || (pom_props && same_pom_properties(&x, &y)) {
                continue;
            }
            if !class || !same_class(&x, &y) {
                return None;
            }
            changed_class = true;
        }
    }
    // 完全相同也可能是插件跳过安装、旧文件仍在，不能据此认定成功。
    changed_class.then_some(())
}

#[test]
fn manifest_only_ignores_main_build_time() {
    let first = b"Manifest-Version: 1.0\r\nBuild-Time: 1\r\nClass-Path: a\r\n";
    assert!(same_manifest(
        first,
        b"Manifest-Version: 1.0\r\nBuild-Time: 2\r\nClass-Path: a\r\n"
    ));
    assert!(!same_manifest(
        first,
        b"Manifest-Version: 1.0\r\nBuild-Time: 2\r\nClass-Path: b\r\n"
    ));
    assert!(!same_manifest(
        b"X: 1\n\nName: a\nBuild-Time: 1\n",
        b"X: 1\n\nName: a\nBuild-Time: 2\n"
    ));
}

#[test]
fn pom_properties_ignores_timestamp_comments_only_in_maven_descriptor() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn class_bytes(ret_opcode: u8) -> Vec<u8> {
        let mut c = Vec::new();
        c.extend_from_slice(&0xCAFEBABEu32.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&52u16.to_be_bytes());
        c.extend_from_slice(&8u16.to_be_bytes());
        c.push(7);
        c.extend_from_slice(&2u16.to_be_bytes());
        for s in ["Demo", "java/lang/Object"] {
            c.push(1);
            c.extend_from_slice(&(s.len() as u16).to_be_bytes());
            c.extend_from_slice(s.as_bytes());
            if s == "java/lang/Object" {
                c.push(7);
                c.extend_from_slice(&3u16.to_be_bytes());
            }
        }
        for s in ["f", "()I", "Code"] {
            c.push(1);
            c.extend_from_slice(&(s.len() as u16).to_be_bytes());
            c.extend_from_slice(s.as_bytes());
        }
        c.extend_from_slice(&0x0021u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&4u16.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&0x0001u16.to_be_bytes());
        c.extend_from_slice(&5u16.to_be_bytes());
        c.extend_from_slice(&6u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&7u16.to_be_bytes());
        c.extend_from_slice(&14u32.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&2u32.to_be_bytes());
        c.extend_from_slice(&[ret_opcode, 0xAC]);
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c
    }

    fn jar_with(ret_opcode: u8, extra_path: &str, extra_body: &[u8]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut cursor);
            z.start_file("Demo.class", SimpleFileOptions::default())
                .unwrap();
            z.write_all(&class_bytes(ret_opcode)).unwrap();
            z.start_file(extra_path, SimpleFileOptions::default())
                .unwrap();
            z.write_all(extra_body).unwrap();
            z.finish().unwrap();
        }
        cursor.into_inner()
    }

    let before = jar_with(
        0x04,
        "META-INF/maven/g/common/pom.properties",
        b"#Generated by Maven\r\n#Mon Dec 28 10:20:01 CST 2026\r\nversion=1.0\r\ngroupId=g\r\nartifactId=common\r\n",
    );
    // 1. 仅 pom.properties 时间戳注释 + 方法体不同 -> 放行复用
    let after_ts = jar_with(
        0x05,
        "META-INF/maven/g/common/pom.properties",
        b"#Generated by Maven\r\n#Mon Dec 28 10:25:00 CST 2026\r\nversion=1.0\r\ngroupId=g\r\nartifactId=common\r\n",
    );
    assert!(compatible(&before, &after_ts).is_some());

    // 2. pom.properties 仅注释变但没有任何 class 变化 -> 不认定为新编译
    let same_class_ts = jar_with(
        0x04,
        "META-INF/maven/g/common/pom.properties",
        b"#Generated by Maven\r\n#Mon Dec 28 10:25:00 CST 2026\r\nversion=1.0\r\ngroupId=g\r\nartifactId=common\r\n",
    );
    assert!(compatible(&before, &same_class_ts).is_none());

    // 3. pom.properties 键值内容改变 -> 必须拒绝
    let after_ver = jar_with(
        0x05,
        "META-INF/maven/g/common/pom.properties",
        b"#Generated by Maven\r\n#Mon Dec 28 10:25:00 CST 2026\r\nversion=2.0\r\ngroupId=g\r\nartifactId=common\r\n",
    );
    assert!(compatible(&before, &after_ver).is_none());

    // 4. 非 META-INF/maven/.../pom.properties 的普通资源文件注释变化 -> 必须拒绝
    let res_before = jar_with(0x04, "app.properties", b"#t1\nk=v\n");
    let res_after = jar_with(0x05, "app.properties", b"#t2\nk=v\n");
    assert!(compatible(&res_before, &res_after).is_none());

    // 5. ZIP 重名条目不得掩盖新 JAR 中的额外/变更类（通过替换文件名构造合法的重名 ZIP 归档）
    let mut dup_old = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut dup_old);
        z.start_file("Demo.class", SimpleFileOptions::default())
            .unwrap();
        z.write_all(&class_bytes(0x04)).unwrap();
        z.start_file("Demx.class", SimpleFileOptions::default())
            .unwrap();
        z.write_all(&class_bytes(0x04)).unwrap();
        z.finish().unwrap();
    }
    let mut dup_bytes = dup_old.into_inner();
    let needle = b"Demx.class";
    let mut pos = 0;
    while let Some(found) = dup_bytes[pos..]
        .windows(needle.len())
        .position(|w| w == needle)
    {
        let idx = pos + found;
        dup_bytes[idx..idx + needle.len()].copy_from_slice(b"Demo.class");
        pos = idx + needle.len();
    }
    let mut extra_new = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut extra_new);
        z.start_file("Demo.class", SimpleFileOptions::default())
            .unwrap();
        z.write_all(&class_bytes(0x05)).unwrap();
        z.start_file("Extra.class", SimpleFileOptions::default())
            .unwrap();
        z.write_all(&class_bytes(0x05)).unwrap();
        z.finish().unwrap();
    }
    assert!(compatible(&dup_bytes, &extra_new.into_inner()).is_none());

    // 6. 含 BootstrapMethods（Java 8+ Lambda / 方法引用）的类仅改方法体时允许 ABI 复用
    fn class_with_bootstrap_methods(ret_opcode: u8) -> Vec<u8> {
        let mut c = Vec::new();
        c.extend_from_slice(&0xCAFEBABEu32.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&52u16.to_be_bytes());
        c.extend_from_slice(&9u16.to_be_bytes()); // constant_pool_count = 9 (indices 1..=8)
        c.push(7); // #1 Class -> #2
        c.extend_from_slice(&2u16.to_be_bytes());
        for s in ["Demo", "java/lang/Object"] {
            c.push(1);
            c.extend_from_slice(&(s.len() as u16).to_be_bytes());
            c.extend_from_slice(s.as_bytes());
            if s == "java/lang/Object" {
                c.push(7); // #4 Class -> #3
                c.extend_from_slice(&3u16.to_be_bytes());
            }
        }
        for s in ["f", "()I", "Code", "BootstrapMethods"] {
            c.push(1); // #5..#8
            c.extend_from_slice(&(s.len() as u16).to_be_bytes());
            c.extend_from_slice(s.as_bytes());
        }
        c.extend_from_slice(&0x0021u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&4u16.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes()); // interfaces
        c.extend_from_slice(&0u16.to_be_bytes()); // fields
        c.extend_from_slice(&1u16.to_be_bytes()); // methods
        c.extend_from_slice(&0x0001u16.to_be_bytes());
        c.extend_from_slice(&5u16.to_be_bytes());
        c.extend_from_slice(&6u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&7u16.to_be_bytes());
        c.extend_from_slice(&14u32.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&2u32.to_be_bytes());
        c.extend_from_slice(&[ret_opcode, 0xAC]);
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        // class attributes: 1 x BootstrapMethods (num_bootstrap_methods = 0)
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&8u16.to_be_bytes());
        c.extend_from_slice(&2u32.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c
    }
    let mut bsm_old = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut bsm_old);
        z.start_file("Demo.class", SimpleFileOptions::default())
            .unwrap();
        z.write_all(&class_with_bootstrap_methods(0x04)).unwrap();
        z.finish().unwrap();
    }
    let mut bsm_new = Cursor::new(Vec::new());
    {
        let mut z = zip::ZipWriter::new(&mut bsm_new);
        z.start_file("Demo.class", SimpleFileOptions::default())
            .unwrap();
        z.write_all(&class_with_bootstrap_methods(0x05)).unwrap();
        z.finish().unwrap();
    }
    assert!(compatible(&bsm_old.into_inner(), &bsm_new.into_inner()).is_some());

    // 7. EnclosingMethod（局部/匿名类）宿主不变时允许复用，宿主变化时必须拒绝
    fn class_with_enclosing(ret_opcode: u8, host_class: &str) -> Vec<u8> {
        let mut c = Vec::new();
        c.extend_from_slice(&0xCAFEBABEu32.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&52u16.to_be_bytes());
        c.extend_from_slice(&11u16.to_be_bytes()); // #1..#10
        c.push(7); // #1 Class -> #2
        c.extend_from_slice(&2u16.to_be_bytes());
        for s in ["Demo", "java/lang/Object"] {
            c.push(1);
            c.extend_from_slice(&(s.len() as u16).to_be_bytes());
            c.extend_from_slice(s.as_bytes());
            if s == "java/lang/Object" {
                c.push(7); // #4 Class -> #3
                c.extend_from_slice(&3u16.to_be_bytes());
            }
        }
        for s in ["f", "()I", "Code", "EnclosingMethod", host_class] {
            c.push(1); // #5..#9
            c.extend_from_slice(&(s.len() as u16).to_be_bytes());
            c.extend_from_slice(s.as_bytes());
        }
        c.push(7); // #10 Class -> #9
        c.extend_from_slice(&9u16.to_be_bytes());
        c.extend_from_slice(&0x0021u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&4u16.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&0x0001u16.to_be_bytes());
        c.extend_from_slice(&5u16.to_be_bytes());
        c.extend_from_slice(&6u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&7u16.to_be_bytes());
        c.extend_from_slice(&14u32.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&2u32.to_be_bytes());
        c.extend_from_slice(&[ret_opcode, 0xAC]);
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&0u16.to_be_bytes());
        c.extend_from_slice(&1u16.to_be_bytes());
        c.extend_from_slice(&8u16.to_be_bytes()); // EnclosingMethod
        c.extend_from_slice(&4u32.to_be_bytes());
        c.extend_from_slice(&10u16.to_be_bytes()); // class_index
        c.extend_from_slice(&0u16.to_be_bytes()); // method_index = 0
        c
    }
    let wrap_class = |bytes: Vec<u8>| {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut cursor);
            z.start_file("Demo.class", SimpleFileOptions::default())
                .unwrap();
            z.write_all(&bytes).unwrap();
            z.finish().unwrap();
        }
        cursor.into_inner()
    };
    assert!(
        compatible(
            &wrap_class(class_with_enclosing(0x04, "OuterA")),
            &wrap_class(class_with_enclosing(0x05, "OuterA")),
        )
        .is_some()
    );
    assert!(
        compatible(
            &wrap_class(class_with_enclosing(0x04, "OuterA")),
            &wrap_class(class_with_enclosing(0x05, "OuterB")),
        )
        .is_none()
    );
}
