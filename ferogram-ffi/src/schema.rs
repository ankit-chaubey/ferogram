//! JSON <-> TL codec driven by `api.tl`. Conventions are listed in `include/ferogram.h`.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ferogram_tl_parser::parse_tl_file;
use ferogram_tl_parser::tl::{Category, Definition, ParameterType, Type};
use serde_json::{Map, Value, json};

const API_TL: &str = include_str!("../../ferogram-tl-types/tl/api.tl");
const VECTOR_ID: u32 = 0x1cb5_c415;
const BOOL_TRUE: u32 = 0x9972_75b5;
const BOOL_FALSE: u32 = 0xbc79_9737;
const JS_SAFE: i64 = 1 << 53;

type R<T> = Result<T, String>;

pub struct Schema {
    pub layer: u32,
    funcs: HashMap<String, Arc<Definition>>,
    ctors: HashMap<String, Arc<Definition>>,
    by_id: HashMap<u32, Arc<Definition>>,
    by_type: HashMap<String, Vec<Arc<Definition>>>,
}

pub fn schema() -> &'static Schema {
    static S: OnceLock<Schema> = OnceLock::new();
    S.get_or_init(Schema::load)
}

fn type_name(t: &Type) -> String {
    let mut s = t.namespace.join(".");
    if !s.is_empty() {
        s.push('.');
    }
    s.push_str(&t.name);
    s
}

fn is_true(t: &Type) -> bool {
    t.name == "true" && t.namespace.is_empty()
}

impl Schema {
    fn load() -> Schema {
        let layer = API_TL
            .lines()
            .find_map(|l| l.trim().strip_prefix("// LAYER "))
            .and_then(|n| n.trim().parse().ok())
            .unwrap_or(0);
        let mut s = Schema {
            layer,
            funcs: HashMap::new(),
            ctors: HashMap::new(),
            by_id: HashMap::new(),
            by_type: HashMap::new(),
        };
        for def in parse_tl_file(API_TL).flatten() {
            let def = Arc::new(def);
            match def.category {
                Category::Functions => {
                    s.funcs.insert(def.full_name(), def);
                }
                Category::Types => {
                    // `vector` and the Bool constructors are built in.
                    if def.name == "vector" || def.id == BOOL_TRUE || def.id == BOOL_FALSE {
                        continue;
                    }
                    s.by_id.insert(def.id, def.clone());
                    s.by_type.entry(type_name(&def.ty)).or_default().push(def.clone());
                    s.ctors.insert(def.full_name(), def);
                }
            }
        }
        s
    }

    pub fn has_function(&self, name: &str) -> bool {
        self.funcs.contains_key(name)
    }

    pub fn info(&self) -> Value {
        json!({
            "layer": self.layer,
            "functions": self.funcs.len(),
            "constructors": self.ctors.len(),
            "types": self.by_type.len(),
        })
    }

    pub fn describe(&self, name: &str) -> Option<Value> {
        let (kind, d) = match self.funcs.get(name) {
            Some(d) => ("function", d),
            None => ("constructor", self.ctors.get(name)?),
        };
        Some(def_json(kind, d))
    }

    pub fn dump(&self) -> Value {
        let mut funcs: Vec<_> = self.funcs.values().collect();
        funcs.sort_by_key(|d| d.full_name());
        let mut ctors: Vec<_> = self.ctors.values().collect();
        ctors.sort_by_key(|d| d.full_name());
        let mut types = Map::new();
        let mut names: Vec<_> = self.by_type.keys().collect();
        names.sort();
        for n in names {
            let mut c: Vec<String> = self.by_type[n].iter().map(|d| d.full_name()).collect();
            c.sort();
            types.insert(n.clone(), json!(c));
        }
        json!({
            "layer": self.layer,
            "functions": funcs.iter().map(|d| def_json("function", d)).collect::<Vec<_>>(),
            "constructors": ctors.iter().map(|d| def_json("constructor", d)).collect::<Vec<_>>(),
            "types": types,
        })
    }

    pub fn encode_type(&self, ty: &str, v: &Value) -> R<Vec<u8>> {
        let t: Type = ty.parse().map_err(|e| format!("bad type \"{ty}\": {e:?}"))?;
        let mut out = Vec::new();
        self.encode_value(&t, v, &mut out)?;
        Ok(out)
    }

    pub fn is_constructor(&self, name: &str) -> bool {
        self.ctors.contains_key(name)
    }

    pub fn param_types(&self, function: &str) -> Option<Vec<(String, Type)>> {
        let d = self.funcs.get(function)?;
        Some(
            d.params
                .iter()
                .filter_map(|p| match &p.ty {
                    ParameterType::Normal { ty, .. } => Some((p.name.clone(), ty.clone())),
                    ParameterType::Flags => None,
                })
                .collect(),
        )
    }

    pub fn decode_type(&self, ty: &str, data: &[u8]) -> R<Value> {
        let t: Type = ty.parse().map_err(|e| format!("bad type \"{ty}\": {e:?}"))?;
        self.decode_value(&t, &mut Cur { b: data, p: 0 })
    }

    pub fn encode_call(&self, name: &str, args: &Value) -> R<Vec<u8>> {
        let def = self
            .funcs
            .get(name)
            .ok_or_else(|| format!("unknown function \"{name}\""))?;
        let obj = args
            .as_object()
            .ok_or_else(|| "arguments must be a JSON object".to_string())?;
        let mut out = Vec::with_capacity(64);
        out.extend_from_slice(&def.id.to_le_bytes());
        self.encode_params(def, obj, &mut out)?;
        Ok(out)
    }

    fn encode_params(&self, def: &Definition, obj: &Map<String, Value>, out: &mut Vec<u8>) -> R<()> {
        let mut flagvals: HashMap<&str, u32> = HashMap::new();
        for p in &def.params {
            if let ParameterType::Normal { ty, flag: Some(fl) } = &p.ty {
                let present = match obj.get(&p.name) {
                    None | Some(Value::Null) => false,
                    Some(v) if is_true(ty) => v.as_bool().unwrap_or(false),
                    Some(_) => true,
                };
                if present {
                    *flagvals.entry(fl.name.as_str()).or_insert(0) |= 1u32 << fl.index;
                }
            }
        }
        for p in &def.params {
            match &p.ty {
                ParameterType::Flags => {
                    let v = flagvals.get(p.name.as_str()).copied().unwrap_or(0);
                    out.extend_from_slice(&v.to_le_bytes());
                }
                ParameterType::Normal { ty, flag } => {
                    if let Some(fl) = flag {
                        let set = flagvals.get(fl.name.as_str()).copied().unwrap_or(0);
                        if set & (1u32 << fl.index) == 0 || is_true(ty) {
                            continue;
                        }
                    }
                    let v = match obj.get(&p.name) {
                        Some(v) if !v.is_null() => v.clone(),
                        _ if flag.is_none() && p.name == "random_id" && ty.name == "long" => {
                            json!(ferogram::random_i64_pub())
                        }
                        _ => return Err(format!("{}: missing parameter \"{}\"", def.full_name(), p.name)),
                    };
                    self.encode_value(ty, &v, out)
                        .map_err(|e| format!("{}.{}: {e}", def.full_name(), p.name))?;
                }
            }
        }
        Ok(())
    }

    fn encode_value(&self, ty: &Type, v: &Value, out: &mut Vec<u8>) -> R<()> {
        if ty.generic_ref {
            // `!X`: a nested function object.
            let obj = v.as_object().ok_or("expected a function object")?;
            let name = obj.get("_").and_then(Value::as_str).ok_or("missing \"_\" function name")?;
            let def = self.funcs.get(name).ok_or_else(|| format!("unknown function \"{name}\""))?;
            out.extend_from_slice(&def.id.to_le_bytes());
            return self.encode_params(def, obj, out);
        }
        if ty.namespace.is_empty() {
            match ty.name.as_str() {
                "int" => {
                    let n = as_i64(v)?;
                    let n = i32::try_from(n).map_err(|_| format!("{n} does not fit in int"))?;
                    out.extend_from_slice(&n.to_le_bytes());
                    return Ok(());
                }
                "long" => {
                    out.extend_from_slice(&as_i64(v)?.to_le_bytes());
                    return Ok(());
                }
                "double" => {
                    let f = v.as_f64().ok_or("expected a number")?;
                    out.extend_from_slice(&f.to_le_bytes());
                    return Ok(());
                }
                "string" => {
                    write_tl_bytes(out, v.as_str().ok_or("expected a string")?.as_bytes());
                    return Ok(());
                }
                "bytes" => {
                    write_tl_bytes(out, &b64(v)?);
                    return Ok(());
                }
                "int128" | "int256" => {
                    let want = if ty.name == "int128" { 16 } else { 32 };
                    let b = b64(v)?;
                    if b.len() != want {
                        return Err(format!("expected {want} bytes, got {}", b.len()));
                    }
                    out.extend_from_slice(&b);
                    return Ok(());
                }
                "Bool" => {
                    let b = v.as_bool().ok_or("expected a boolean")?;
                    out.extend_from_slice(&(if b { BOOL_TRUE } else { BOOL_FALSE }).to_le_bytes());
                    return Ok(());
                }
                "true" => return Ok(()),
                "Vector" | "vector" => {
                    let arr = v.as_array().ok_or("expected an array")?;
                    let inner = ty.generic_arg.as_deref().ok_or("vector without element type")?;
                    if ty.name == "Vector" {
                        out.extend_from_slice(&VECTOR_ID.to_le_bytes());
                    }
                    out.extend_from_slice(&(arr.len() as i32).to_le_bytes());
                    for (i, item) in arr.iter().enumerate() {
                        self.encode_value(inner, item, out).map_err(|e| format!("[{i}]: {e}"))?;
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        let tname = type_name(ty);
        let def = self.pick_ctor(&tname, v)?;
        if !ty.bare {
            out.extend_from_slice(&def.id.to_le_bytes());
        }
        let empty = Map::new();
        let obj = v.as_object().unwrap_or(&empty);
        self.encode_params(&def, obj, out)
    }

    fn pick_ctor(&self, tname: &str, v: &Value) -> R<Arc<Definition>> {
        let named = match v {
            Value::String(s) => Some(s.as_str()),
            Value::Object(o) => o.get("_").and_then(Value::as_str),
            _ => return Err(format!("expected an object for type {tname}")),
        };
        let list = self
            .by_type
            .get(tname)
            .ok_or_else(|| format!("unknown type \"{tname}\""))?;
        match named {
            Some(n) => {
                let d = self.ctors.get(n).ok_or_else(|| format!("unknown constructor \"{n}\""))?;
                if type_name(&d.ty) != tname {
                    return Err(format!("\"{n}\" is a {}, expected {tname}", type_name(&d.ty)));
                }
                Ok(d.clone())
            }
            None if list.len() == 1 => Ok(list[0].clone()),
            None => Err(format!("type {tname} has {} constructors; set \"_\"", list.len())),
        }
    }

    pub fn decode_reply(&self, name: &str, data: &[u8]) -> R<Value> {
        let def = self
            .funcs
            .get(name)
            .ok_or_else(|| format!("unknown function \"{name}\""))?;
        let mut c = Cur { b: data, p: 0 };
        self.decode_value(&def.ty, &mut c)
    }

    fn decode_value(&self, ty: &Type, c: &mut Cur) -> R<Value> {
        if ty.namespace.is_empty() && !ty.generic_ref {
            match ty.name.as_str() {
                "int" => return Ok(json!(c.i32()?)),
                "long" => return Ok(long_json(c.i64()?)),
                "double" => return Ok(json!(f64::from_le_bytes(c.take(8)?.try_into().unwrap()))),
                "string" => {
                    return Ok(Value::String(String::from_utf8_lossy(&c.tl_bytes()?).into_owned()));
                }
                "bytes" => return Ok(Value::String(B64.encode(c.tl_bytes()?))),
                "int128" => return Ok(Value::String(B64.encode(c.take(16)?))),
                "int256" => return Ok(Value::String(B64.encode(c.take(32)?))),
                "true" => return Ok(Value::Bool(true)),
                "Bool" => {
                    return match c.u32()? {
                        BOOL_TRUE => Ok(Value::Bool(true)),
                        BOOL_FALSE => Ok(Value::Bool(false)),
                        id => Err(format!("expected Bool, got {id:08x}")),
                    };
                }
                "Vector" | "vector" => {
                    if ty.name == "Vector" {
                        let id = c.u32()?;
                        if id != VECTOR_ID {
                            return Err(format!("expected vector, got {id:08x}"));
                        }
                    }
                    let n = c.i32()?;
                    if !(0..=10_000_000).contains(&n) {
                        return Err(format!("bad vector length {n}"));
                    }
                    let inner = ty.generic_arg.as_deref().ok_or("vector without element type")?;
                    let mut v = Vec::with_capacity((n as usize).min(4096));
                    for _ in 0..n {
                        v.push(self.decode_value(inner, c)?);
                    }
                    return Ok(Value::Array(v));
                }
                _ => {}
            }
        }
        if ty.generic_ref {
            return self.decode_any(c);
        }
        if ty.bare {
            let list = self
                .by_type
                .get(&type_name(ty))
                .filter(|l| l.len() == 1)
                .ok_or_else(|| format!("cannot decode bare type {}", type_name(ty)))?;
            return self.decode_ctor(&list[0].clone(), c);
        }
        if !self.by_type.contains_key(&type_name(ty)) {
            return Err(format!("unknown type \"{}\"", type_name(ty)));
        }
        self.decode_any(c)
    }

    fn decode_any(&self, c: &mut Cur) -> R<Value> {
        let id = c.u32()?;
        match id {
            BOOL_TRUE => Ok(Value::Bool(true)),
            BOOL_FALSE => Ok(Value::Bool(false)),
            VECTOR_ID => Err("cannot decode an untyped vector".into()),
            _ => {
                let def = self
                    .by_id
                    .get(&id)
                    .ok_or_else(|| format!("unknown constructor id {id:08x} (schema layer {})", self.layer))?
                    .clone();
                self.decode_ctor(&def, c)
            }
        }
    }

    fn decode_ctor(&self, def: &Definition, c: &mut Cur) -> R<Value> {
        let mut m = Map::new();
        m.insert("_".into(), Value::String(def.full_name()));
        let mut flagvals: HashMap<&str, u32> = HashMap::new();
        for p in &def.params {
            match &p.ty {
                ParameterType::Flags => {
                    flagvals.insert(p.name.as_str(), c.u32()?);
                }
                ParameterType::Normal { ty, flag } => {
                    if let Some(fl) = flag {
                        let set = flagvals.get(fl.name.as_str()).copied().unwrap_or(0);
                        if set & (1u32 << fl.index) == 0 {
                            continue;
                        }
                        if is_true(ty) {
                            m.insert(p.name.clone(), Value::Bool(true));
                            continue;
                        }
                    }
                    let v = self
                        .decode_value(ty, c)
                        .map_err(|e| format!("{}.{}: {e}", def.full_name(), p.name))?;
                    m.insert(p.name.clone(), v);
                }
            }
        }
        Ok(Value::Object(m))
    }
}

fn def_json(kind: &str, d: &Definition) -> Value {
    let params: Vec<Value> = d
        .params
        .iter()
        .map(|p| match &p.ty {
            ParameterType::Flags => json!({"name": p.name, "type": "#", "computed": true}),
            ParameterType::Normal { ty, flag } => json!({
                "name": p.name,
                "type": ty.to_string(),
                "optional": flag.is_some(),
                "flag": flag.as_ref().map(|f| format!("{}.{}", f.name, f.index)),
            }),
        })
        .collect();
    json!({
        "kind": kind,
        "name": d.full_name(),
        "id": format!("{:08x}", d.id),
        "returns": d.ty.to_string(),
        "params": params,
        "tl": d.to_string(),
    })
}

fn as_i64(v: &Value) -> R<i64> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|u| u as i64))
            .ok_or_else(|| "expected an integer".to_string()),
        Value::String(s) => s.trim().parse().map_err(|_| format!("\"{s}\" is not an integer")),
        Value::Bool(b) => Ok(*b as i64),
        _ => Err("expected an integer".into()),
    }
}

pub(crate) fn long_json(n: i64) -> Value {
    if (-JS_SAFE..=JS_SAFE).contains(&n) {
        json!(n)
    } else {
        Value::String(n.to_string())
    }
}

fn b64(v: &Value) -> R<Vec<u8>> {
    let s = v.as_str().ok_or("expected a base64 string")?;
    B64.decode(s.trim()).map_err(|e| format!("bad base64: {e}"))
}

fn write_tl_bytes(out: &mut Vec<u8>, b: &[u8]) {
    let start = out.len();
    if b.len() < 254 {
        out.push(b.len() as u8);
    } else {
        out.push(254);
        out.extend_from_slice(&(b.len() as u32).to_le_bytes()[..3]);
    }
    out.extend_from_slice(b);
    while !(out.len() - start).is_multiple_of(4) {
        out.push(0);
    }
}

struct Cur<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        let end = self.p.checked_add(n).filter(|e| *e <= self.b.len());
        let end = end.ok_or_else(|| "unexpected end of data".to_string())?;
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }
    fn u32(&mut self) -> R<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> R<i32> {
        Ok(self.u32()? as i32)
    }
    fn i64(&mut self) -> R<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn tl_bytes(&mut self) -> R<Vec<u8>> {
        let first = self.take(1)?[0] as usize;
        let (len, header) = if first == 254 {
            let l = self.take(3)?;
            (l[0] as usize | (l[1] as usize) << 8 | (l[2] as usize) << 16, 4)
        } else {
            (first, 1)
        };
        let data = self.take(len)?.to_vec();
        let pad = (4 - (header + len) % 4) % 4;
        self.take(pad)?;
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_loads() {
        let s = schema();
        assert!(s.layer >= 200, "layer {}", s.layer);
        assert!(s.funcs.len() > 800, "functions {}", s.funcs.len());
        assert!(s.has_function("messages.sendMessage"));
        assert!(s.has_function("users.getUsers"));
    }

    #[test]
    fn encodes_vector_of_boxed() {
        let s = schema();
        let b = s
            .encode_call("users.getUsers", &json!({"id": [{"_": "inputUserSelf"}, "inputUserSelf"]}))
            .unwrap();
        let id = s.funcs["users.getUsers"].id;
        assert_eq!(&b[..4], &id.to_le_bytes());
        assert_eq!(&b[4..8], &VECTOR_ID.to_le_bytes());
        assert_eq!(&b[8..12], &2i32.to_le_bytes());
        assert_eq!(&b[12..16], &0xf7c1_b13fu32.to_le_bytes());
        assert_eq!(&b[16..20], &0xf7c1_b13fu32.to_le_bytes());
        assert_eq!(b.len(), 20);
    }

    #[test]
    fn flags_are_computed_and_random_id_filled() {
        let s = schema();
        let a = s
            .encode_call("messages.sendMessage", &json!({"peer": "inputPeerSelf", "message": "hi"}))
            .unwrap();
        let b = s
            .encode_call(
                "messages.sendMessage",
                &json!({"peer": "inputPeerSelf", "message": "hi", "silent": true, "random_id": "5"}),
            )
            .unwrap();
        assert_eq!(u32::from_le_bytes(a[4..8].try_into().unwrap()), 0);
        let silent = u32::from_le_bytes(b[4..8].try_into().unwrap());
        assert_ne!(silent, 0, "silent flag bit must be set");
        assert_eq!(silent.count_ones(), 1);
        assert_eq!(&b[b.len() - 8..], &5i64.to_le_bytes());
    }

    #[test]
    fn missing_and_wrong_args_error() {
        let s = schema();
        let e = s.encode_call("messages.sendMessage", &json!({"message": "hi"})).unwrap_err();
        assert!(e.contains("peer"), "{e}");
        let e = s
            .encode_call("users.getUsers", &json!({"id": [{"_": "inputPeerSelf"}]}))
            .unwrap_err();
        assert!(e.contains("expected InputUser"), "{e}");
        assert!(s.encode_call("nope.nothing", &json!({})).is_err());
    }

    #[test]
    fn decode_roundtrip_boxed_and_bool() {
        let s = schema();
        let user = s.ctors.get("userEmpty").expect("userEmpty");
        let mut raw = Vec::new();
        raw.extend_from_slice(&VECTOR_ID.to_le_bytes());
        raw.extend_from_slice(&1i32.to_le_bytes());
        raw.extend_from_slice(&user.id.to_le_bytes());
        raw.extend_from_slice(&123456789012345i64.to_le_bytes());
        let v = s.decode_reply("users.getUsers", &raw).unwrap();
        assert_eq!(v[0]["_"], "userEmpty");
        assert_eq!(v[0]["id"], 123456789012345i64);

        let t = s.decode_reply("account.checkUsername", &BOOL_TRUE.to_le_bytes()).unwrap();
        assert_eq!(t, Value::Bool(true));
        assert!(s.decode_reply("users.getUsers", &[1, 2]).is_err());
    }

    #[test]
    fn string_padding_roundtrip() {
        for n in [0usize, 1, 2, 3, 4, 253, 254, 255, 1000] {
            let data = vec![b'x'; n];
            let mut out = Vec::new();
            write_tl_bytes(&mut out, &data);
            assert_eq!(out.len() % 4, 0, "len {n}");
            let mut c = Cur { b: &out, p: 0 };
            assert_eq!(c.tl_bytes().unwrap(), data, "len {n}");
            assert_eq!(c.p, out.len());
        }
    }

    #[test]
    fn dump_lists_everything() {
        let d = schema().dump();
        assert_eq!(d["functions"].as_array().unwrap().len(), schema().funcs.len());
        assert_eq!(d["constructors"].as_array().unwrap().len(), schema().ctors.len());
        assert!(d["types"]["InputPeer"].as_array().unwrap().len() >= 5);
    }

    #[test]
    fn describe_works() {
        let d = schema().describe("messages.sendMessage").unwrap();
        assert_eq!(d["kind"], "function");
        assert!(d["params"].as_array().unwrap().iter().any(|p| p["name"] == "peer"));
    }

    use ferogram_tl_types as tl;
    use ferogram_tl_types::{Deserializable as _, Serializable as _};

    #[test]
    fn matches_typed_encoder_plain() {
        let typed = tl::functions::messages::GetHistory {
            peer: tl::enums::InputPeer::User(tl::types::InputPeerUser { user_id: 777, access_hash: -42 }),
            offset_id: 0,
            offset_date: 0,
            add_offset: -5,
            limit: 100,
            max_id: 0,
            min_id: 0,
            hash: 0,
        }
        .to_bytes();
        let ours = schema()
            .encode_call(
                "messages.getHistory",
                &json!({
                    "peer": {"_":"inputPeerUser","user_id":777,"access_hash":-42},
                    "offset_id":0,"offset_date":0,"add_offset":-5,"limit":100,
                    "max_id":0,"min_id":0,"hash":0
                }),
            )
            .unwrap();
        assert_eq!(ours, typed);
    }

    #[test]
    fn matches_typed_encoder_with_flags_and_vectors() {
        let typed = tl::functions::messages::SendMessage {
            no_webpage: false,
            silent: true,
            background: false,
            clear_draft: false,
            noforwards: false,
            update_stickersets_order: false,
            invert_media: false,
            allow_paid_floodskip: false,
            peer: tl::enums::InputPeer::PeerSelf,
            reply_to: None,
            message: "hé llo \u{1F600}".into(),
            random_id: 9_007_199_254_740_993, // > 2^53: must go through a string
            reply_markup: None,
            entities: Some(vec![tl::enums::MessageEntity::Bold(tl::types::MessageEntityBold {
                offset: 0,
                length: 2,
            })]),
            schedule_date: Some(1_700_000_000),
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: Some(5),
            allow_paid_stars: None,
            suggested_post: None,
            rich_message: None,
        }
        .to_bytes();
        let ours = schema()
            .encode_call(
                "messages.sendMessage",
                &json!({
                    "silent": true,
                    "peer": "inputPeerSelf",
                    "message": "hé llo \u{1F600}",
                    "random_id": "9007199254740993",
                    "entities": [{"_":"messageEntityBold","offset":0,"length":2}],
                    "schedule_date": 1_700_000_000,
                    "effect": 5
                }),
            )
            .unwrap();
        assert_eq!(ours, typed);
    }

    #[test]
    fn decodes_what_the_typed_encoder_writes() {
        let media = tl::enums::InputMedia::PhotoExternal(tl::types::InputMediaPhotoExternal {
            spoiler: true,
            url: "https://example.org/a.jpg".into(),
            ttl_seconds: Some(5),
        });
        let raw = media.to_bytes();
        let ty: Type = "InputMedia".parse().unwrap();
        let v = schema().decode_value(&ty, &mut Cur { b: &raw, p: 0 }).unwrap();
        assert_eq!(v["_"], "inputMediaPhotoExternal");
        assert_eq!(v["spoiler"], true);
        assert_eq!(v["url"], "https://example.org/a.jpg");
        assert_eq!(v["ttl_seconds"], 5);

        // re-encoding gives the same bytes
        let again = {
            let mut out = Vec::new();
            schema().encode_value(&ty, &v, &mut out).unwrap();
            out
        };
        assert_eq!(again, raw);
        let _ = tl::enums::InputMedia::from_bytes(&again).unwrap();
    }

    #[test]
    fn decode_type_from_typed_values() {
        let peer = tl::enums::Peer::User(tl::types::PeerUser { user_id: 5 });
        let v = schema().decode_type("Peer", &peer.to_bytes()).unwrap();
        assert_eq!(v["_"], "peerUser");
        assert_eq!(v["user_id"], 5);
        assert!(schema().decode_type("NoSuchType", &peer.to_bytes()).is_err());
    }
}
