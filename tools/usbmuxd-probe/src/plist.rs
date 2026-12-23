//! Minimal XML plist encode/decode — only what the usbmuxd protocol needs:
//! dict, array, string, integer, real, true/false, data (base64).

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Dict(BTreeMap<String, Value>),
    Array(Vec<Value>),
    String(String),
    Integer(i64),
    Real(f64),
    Bool(bool),
    Data(Vec<u8>),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Dict(d) => d.get(key),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Integer(i) => Some(*i),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }
}

pub fn dict(pairs: &[(&str, Value)]) -> Value {
    Value::Dict(pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect())
}

// ---------- encode ----------

fn escape(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
}

fn encode_value(v: &Value, out: &mut String) {
    match v {
        Value::Dict(d) => {
            out.push_str("<dict>");
            for (k, val) in d {
                out.push_str("<key>");
                escape(k, out);
                out.push_str("</key>");
                encode_value(val, out);
            }
            out.push_str("</dict>");
        }
        Value::Array(a) => {
            out.push_str("<array>");
            for item in a {
                encode_value(item, out);
            }
            out.push_str("</array>");
        }
        Value::String(s) => {
            out.push_str("<string>");
            escape(s, out);
            out.push_str("</string>");
        }
        Value::Integer(i) => out.push_str(&format!("<integer>{i}</integer>")),
        Value::Real(r) => out.push_str(&format!("<real>{r}</real>")),
        Value::Bool(true) => out.push_str("<true/>"),
        Value::Bool(false) => out.push_str("<false/>"),
        Value::Data(bytes) => {
            out.push_str("<data>");
            out.push_str(&base64_encode(bytes));
            out.push_str("</data>");
        }
    }
}

pub fn encode(v: &Value) -> Vec<u8> {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">",
    );
    encode_value(v, &mut s);
    s.push_str("</plist>\n");
    s.into_bytes()
}

// ---------- decode ----------

struct Parser<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.s.len() && self.s.as_bytes()[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    /// Consume `<tag ...>` or `<tag/>`; returns (tag, self_closing).
    fn open_tag(&mut self) -> Result<(String, bool), String> {
        self.skip_ws();
        let rest = &self.s[self.pos..];
        if !rest.starts_with('<') {
            return Err(format!("expected '<' at {}", self.pos));
        }
        let end = rest.find('>').ok_or("unterminated tag")?;
        let inner = &rest[1..end];
        let self_closing = inner.ends_with('/');
        let name = inner
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_string();
        self.pos += end + 1;
        Ok((name, self_closing))
    }

    fn close_tag(&mut self, expect: &str) -> Result<(), String> {
        self.skip_ws();
        let rest = &self.s[self.pos..];
        let want = format!("</{expect}>");
        if rest.starts_with(&want) {
            self.pos += want.len();
            Ok(())
        } else {
            Err(format!("expected {want} at {}", self.pos))
        }
    }

    /// Raw text up to the next '<', XML-unescaped.
    fn text(&mut self) -> String {
        let rest = &self.s[self.pos..];
        let end = rest.find('<').unwrap_or(rest.len());
        let raw = &rest[..end];
        self.pos += end;
        unescape(raw)
    }

    fn value(&mut self) -> Result<Value, String> {
        let (tag, self_closing) = self.open_tag()?;
        match tag.as_str() {
            "dict" => {
                if self_closing {
                    return Ok(Value::Dict(BTreeMap::new()));
                }
                let mut map = BTreeMap::new();
                loop {
                    self.skip_ws();
                    if self.s[self.pos..].starts_with("</dict>") {
                        self.pos += "</dict>".len();
                        break;
                    }
                    let (ktag, _) = self.open_tag()?;
                    if ktag != "key" {
                        return Err(format!("expected <key>, got <{ktag}>"));
                    }
                    let key = self.text();
                    self.close_tag("key")?;
                    let val = self.value()?;
                    map.insert(key, val);
                }
                Ok(Value::Dict(map))
            }
            "array" => {
                if self_closing {
                    return Ok(Value::Array(Vec::new()));
                }
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    if self.s[self.pos..].starts_with("</array>") {
                        self.pos += "</array>".len();
                        break;
                    }
                    items.push(self.value()?);
                }
                Ok(Value::Array(items))
            }
            "string" => {
                if self_closing {
                    return Ok(Value::String(String::new()));
                }
                let t = self.text();
                self.close_tag("string")?;
                Ok(Value::String(t))
            }
            "integer" => {
                let t = self.text();
                self.close_tag("integer")?;
                t.trim()
                    .parse::<i64>()
                    .map(Value::Integer)
                    .map_err(|e| e.to_string())
            }
            "real" => {
                let t = self.text();
                self.close_tag("real")?;
                t.trim()
                    .parse::<f64>()
                    .map(Value::Real)
                    .map_err(|e| e.to_string())
            }
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            "data" => {
                let t = self.text();
                self.close_tag("data")?;
                Ok(Value::Data(base64_decode(&t)?))
            }
            "date" => {
                // Not needed by usbmuxd; keep as string.
                let t = self.text();
                self.close_tag("date")?;
                Ok(Value::String(t))
            }
            other => Err(format!("unsupported plist tag <{other}>")),
        }
    }
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

pub fn decode(bytes: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    // Skip XML declaration / DOCTYPE up to <plist ...>, then parse the value.
    let plist_start = text.find("<plist").ok_or("no <plist> element")?;
    let mut p = Parser {
        s: text,
        pos: plist_start,
    };
    let (tag, _) = p.open_tag()?;
    if tag != "plist" {
        return Err(format!("expected <plist>, got <{tag}>"));
    }
    p.value()
}

// ---------- base64 (standard alphabet, with padding) ----------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

pub fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::new();
    for chunk in clean.chunks(4) {
        if chunk.len() < 4 {
            return Err("truncated base64".into());
        }
        let mut vals = [0u32; 4];
        let mut pad = 0;
        for (i, &c) in chunk.iter().enumerate() {
            if c == b'=' {
                pad += 1;
                vals[i] = 0;
            } else {
                vals[i] = B64
                    .iter()
                    .position(|&x| x == c)
                    .ok_or("invalid base64 char")? as u32;
            }
        }
        let n = (vals[0] << 18) | (vals[1] << 12) | (vals[2] << 6) | vals[3];
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_dict() {
        let v = dict(&[
            ("MessageType", Value::String("ListDevices".into())),
            ("DeviceID", Value::Integer(3)),
            ("PortNumber", Value::Integer(41756)),
            ("Flag", Value::Bool(true)),
            ("Blob", Value::Data(vec![0xDE, 0xAD, 0xBE, 0xEF])),
            (
                "Nested",
                dict(&[("ConnectionType", Value::String("USB".into()))]),
            ),
        ]);
        let bytes = encode(&v);
        let back = decode(&bytes).unwrap();
        assert_eq!(v, back);
    }

    #[test]
    fn parses_usbmuxd_list_devices_reply() {
        // Shape of a real usbmuxd ListDevices reply (values illustrative).
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>DeviceList</key>
	<array>
		<dict>
			<key>DeviceID</key>
			<integer>7</integer>
			<key>MessageType</key>
			<string>Attached</string>
			<key>Properties</key>
			<dict>
				<key>ConnectionType</key>
				<string>USB</string>
				<key>DeviceID</key>
				<integer>7</integer>
				<key>LocationID</key>
				<integer>336592896</integer>
				<key>ProductID</key>
				<integer>4776</integer>
				<key>SerialNumber</key>
				<string>00008120-001A2B3C4D5E6F70</string>
			</dict>
		</dict>
	</array>
</dict>
</plist>"#;
        let v = decode(xml).unwrap();
        let list = v.get("DeviceList").unwrap().as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].get("DeviceID").unwrap().as_int(), Some(7));
        let props = list[0].get("Properties").unwrap();
        assert_eq!(props.get("ConnectionType").unwrap().as_str(), Some("USB"));
        assert_eq!(
            props.get("SerialNumber").unwrap().as_str(),
            Some("00008120-001A2B3C4D5E6F70")
        );
    }

    #[test]
    fn parses_result_reply_and_empty_array() {
        let xml = br#"<plist version="1.0"><dict><key>MessageType</key><string>Result</string><key>Number</key><integer>0</integer></dict></plist>"#;
        let v = decode(xml).unwrap();
        assert_eq!(v.get("Number").unwrap().as_int(), Some(0));

        let empty = br#"<plist version="1.0"><dict><key>DeviceList</key><array/></dict></plist>"#;
        let v = decode(empty).unwrap();
        assert_eq!(v.get("DeviceList").unwrap().as_array().unwrap().len(), 0);
    }

    #[test]
    fn base64_known_vectors() {
        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_encode(b"Ma"), "TWE=");
        assert_eq!(base64_encode(b"M"), "TQ==");
        assert_eq!(base64_decode("TWFu").unwrap(), b"Man");
        assert_eq!(base64_decode("TWE=").unwrap(), b"Ma");
        assert_eq!(base64_decode("TQ==").unwrap(), b"M");
    }
}
