//! The form of a Unyt app link, as `docs/app-links.md` in the pinned `unyt-app` commit
//! describes it.
//!
//! One parser reads every action and one renderer writes them, so a link that this
//! crate makes is checked by the same rules as one that it is given. Unyt's own parser
//! (`services/deep-link-grammar.ts`) is the authority. This one is stricter in a few
//! places, such as refusing a link with both `amount` and `price`, and it does not check
//! what only the app can: whether the units, the price table or the agreement exist.

use std::fmt;

/// The most characters that a link may hold.
pub const MAX_LENGTH: usize = 2000;

const HTTPS_HOSTS: [&str; 2] = ["link.unyt.co", "link.unyt.dev"];
const SCHEMES: [&str; 3] = ["unyt", "unyt-sandbox", "unyt-app-dev"];

/// Why a link is not valid. The text names the parameter, if one is at fault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkError(pub String);

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LinkError {}

fn refuse<T>(message: impl Into<String>) -> Result<T, LinkError> {
    Err(LinkError(message.into()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Pay,
    Request,
    Trade,
    View,
    AgreementPay,
    AgreementRequest,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pay => "pay",
            Self::Request => "request",
            Self::Trade => "trade",
            Self::View => "view",
            Self::AgreementPay => "agreement-pay",
            Self::AgreementRequest => "agreement-request",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [
            Self::Pay,
            Self::Request,
            Self::Trade,
            Self::View,
            Self::AgreementPay,
            Self::AgreementRequest,
        ]
        .into_iter()
        .find(|action| action.name() == name)
    }

    /// Names that may appear, and which of them may repeat.
    fn names(self) -> (&'static [&'static str], &'static [&'static str]) {
        match self {
            Self::Pay | Self::Request => (&["to", "amount", "memo", "price", "unit"], &["amount"]),
            Self::Trade => (
                &[
                    "to",
                    "give",
                    "get",
                    "memo",
                    "give_price",
                    "give_unit",
                    "get_price",
                    "get_unit",
                ],
                &["give", "get"],
            ),
            Self::View => (&["transaction"], &[]),
            Self::AgreementPay | Self::AgreementRequest => (
                &["agreement", "role", "amount", "inputs", "price", "unit"],
                &["amount"],
            ),
        }
    }

    fn required(self) -> &'static [&'static str] {
        match self {
            Self::View => &["transaction"],
            Self::AgreementPay | Self::AgreementRequest => &["agreement", "role"],
            _ => &[],
        }
    }
}

/// A link that has passed every rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// `https://link.unyt.dev`, or a scheme such as `unyt-app-dev://`. In lower case.
    pub base: String,
    pub network: String,
    pub action: Action,
    /// Decoded, in the order they were given. Names the action does not list are
    /// dropped, as the app does.
    pub params: Vec<(String, String)>,
}

impl Link {
    /// Builds a link from decoded values, and checks it by reading it back.
    pub fn build(
        base: &str,
        network: &str,
        action: Action,
        params: Vec<(String, String)>,
    ) -> Result<Self, LinkError> {
        let text = render(base, network, action, &params);
        let link = parse(&text)?;
        if link.params.len() != params.len() {
            return refuse("a parameter that this action does not take");
        }
        Ok(link)
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn all(&self, name: &str) -> Vec<&str> {
        self.params
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    /// The text to give to a person. Same as [`parse`] reads.
    pub fn to_text(&self) -> String {
        render(&self.base, &self.network, self.action, &self.params)
    }
}

impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_text())
    }
}

fn render(base: &str, network: &str, action: Action, params: &[(String, String)]) -> String {
    let head = if base.ends_with("://") {
        format!("{base}{network}")
    } else {
        format!("{}/{network}", base.trim_end_matches('/'))
    };
    let mut text = format!("{head}/{}", action.name());
    for (index, (name, value)) in params.iter().enumerate() {
        text.push(if index == 0 { '?' } else { '&' });
        text.push_str(name);
        text.push('=');
        encode(value, &mut text);
    }
    text
}

/// Like JavaScript's `encodeURIComponent`, except that it also encodes `!'()*`.
fn encode(value: &str, out: &mut String) {
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
}

fn decode(name: &str, value: &str) -> Result<String, LinkError> {
    let bad = || LinkError(format!("`{name}` is not valid percent-encoded UTF-8"));
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'%' => {
                let hex = value.get(at + 1..at + 3).ok_or_else(bad)?;
                if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(bad());
                }
                out.push(u8::from_str_radix(hex, 16).map_err(|_| bad())?);
                at += 3;
            }
            b'+' => {
                out.push(b' ');
                at += 1;
            }
            byte => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| bad())
}

/// Reads and checks a link.
pub fn parse(text: &str) -> Result<Link, LinkError> {
    // The app counts as JavaScript does.
    if text.encode_utf16().count() > MAX_LENGTH {
        return refuse(format!("the link is longer than {MAX_LENGTH} characters"));
    }
    if text.chars().any(|c| c.is_control() || c == ' ') {
        return refuse("the link holds a space or control character");
    }
    if text.contains('#') {
        return refuse("a link has no `#` part");
    }
    let (scheme, rest) = text
        .split_once("://")
        .ok_or_else(|| LinkError("the link has no scheme".into()))?;
    let scheme = scheme.to_ascii_lowercase();
    let (base, rest) = if scheme == "https" {
        let (host, rest) = rest
            .split_once('/')
            .ok_or_else(|| LinkError("the link has no path".into()))?;
        if host.contains('@') || host.contains(':') {
            return refuse("a link has no user and no port");
        }
        let host = host.to_ascii_lowercase();
        if !HTTPS_HOSTS.contains(&host.as_str()) {
            return refuse(format!("`{host}` is not a Unyt link domain"));
        }
        (format!("https://{host}"), rest)
    } else if SCHEMES.contains(&scheme.as_str()) {
        (format!("{scheme}://"), rest)
    } else {
        return refuse(format!("`{scheme}` is not a Unyt link scheme"));
    };
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let segments: Vec<&str> = path.split('/').collect();
    let [network, action] = segments[..] else {
        return refuse("the path must be the network and the action");
    };
    shape("network", network, "uhC0k")?;
    let action = Action::from_name(action)
        .ok_or_else(|| LinkError(format!("`{action}` is not an action of an app link")))?;

    let (allowed, repeats) = action.names();
    let mut params: Vec<(String, String)> = Vec::new();
    if !query.is_empty() {
        for pair in query.split('&') {
            // As in the app, a pair without `=` has an empty value, and a name can be
            // percent-encoded. The app ignores a name that the action does not list.
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let Ok(name) = decode("name", name) else {
                continue;
            };
            let Some(name) = allowed.iter().find(|allowed| **allowed == name).copied() else {
                continue;
            };
            let value = decode(name, value)?;
            if !repeats.contains(&name) && params.iter().any(|(key, _)| key == name) {
                return refuse(format!("`{name}` appears twice"));
            }
            params.push((name.to_owned(), value));
        }
    }
    let link = Link {
        base,
        network: network.to_owned(),
        action,
        params,
    };
    for name in action.required() {
        if link.param(name).is_none() {
            return refuse(format!("`{name}` is required"));
        }
    }
    check_values(&link)?;
    Ok(link)
}

fn check_values(link: &Link) -> Result<(), LinkError> {
    let mut units: Vec<(&str, Vec<&str>)> = Vec::new();
    for (name, value) in &link.params {
        match name.as_str() {
            "to" => shape(name, value, "uhCAk")?,
            "transaction" | "agreement" => shape(name, value, "uhCkk")?,
            "memo" => text(name, value)?,
            "role" => {
                text(name, value)?;
                if value == "executor" || value.is_empty() {
                    return refuse("`role` cannot be empty or `executor`");
                }
            }
            "amount" | "give" | "get" => {
                let unit = amount(name, value)?;
                let seen = match units.iter_mut().find(|(key, _)| key == name) {
                    Some((_, seen)) => seen,
                    None => {
                        units.push((name, Vec::new()));
                        &mut units.last_mut().expect("just pushed").1
                    }
                };
                if seen.contains(&unit) {
                    return refuse(format!("`{name}` names the unit `{unit}` twice"));
                }
                seen.push(unit);
            }
            "price" | "give_price" | "get_price" => price(name, value)?,
            "unit" | "give_unit" | "get_unit" => symbol(name, value)?,
            "inputs" => inputs(value)?,
            _ => {}
        }
    }
    if link.action == Action::Trade {
        let gives = side(link, "give", "give_unit");
        if side(link, "get", "get_unit")
            .iter()
            .any(|unit| gives.contains(unit))
        {
            return refuse("a trade cannot name one unit in both `give` and `get`");
        }
    }
    // A price takes the place of the amounts on its side, and needs the unit that pays it.
    for (price, unit, amounts) in [
        ("price", "unit", &["amount"][..]),
        ("give_price", "give_unit", &["give"][..]),
        ("get_price", "get_unit", &["get"][..]),
    ] {
        let (has_price, has_unit) = (link.param(price).is_some(), link.param(unit).is_some());
        if has_price != has_unit {
            return refuse(format!("`{price}` and `{unit}` go together"));
        }
        if has_price && amounts.iter().any(|name| link.param(name).is_some()) {
            return refuse(format!("`{price}` takes the place of `{}`", amounts[0]));
        }
    }
    Ok(())
}

/// The units on one side of a trade.
fn side<'a>(link: &'a Link, amounts: &str, unit: &str) -> Vec<&'a str> {
    let amounts = link.all(amounts).into_iter();
    let units = amounts.filter_map(|amount| amount.split_once(' ').map(|(_, unit)| unit));
    units.chain(link.param(unit)).collect()
}

/// `prefix` and 48 letters, digits, `-` or `_`.
fn shape(name: &str, value: &str, prefix: &str) -> Result<(), LinkError> {
    let well_formed = value.len() == 53
        && value.starts_with(prefix)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if well_formed {
        Ok(())
    } else {
        refuse(format!(
            "`{name}` must be `{prefix}` and 48 more characters"
        ))
    }
}

/// The only control character in text is the line feed. No direction or separator
/// characters either, which could make text read differently from how it is stored.
fn text(name: &str, value: &str) -> Result<(), LinkError> {
    let bad = |c: char| {
        (c.is_control() && c != '\n')
            || matches!(
                c,
                '\u{061C}'
                    | '\u{200E}'
                    | '\u{200F}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
    };
    if value.chars().any(bad) {
        refuse(format!("`{name}` holds a control or direction character"))
    } else {
        Ok(())
    }
}

/// A number above zero, as digits with an optional fraction.
pub fn positive_number(value: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let well_formed = match value.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(value),
    };
    well_formed && value.bytes().any(|b| (b'1'..=b'9').contains(&b))
}

/// Whether the network has the unit is for whoever knows the network.
fn symbol(name: &str, value: &str) -> Result<(), LinkError> {
    if value.is_empty() || value.contains(char::is_whitespace) {
        return refuse(format!("`{name}` must be a unit symbol"));
    }
    text(name, value)
}

/// Returns the unit.
fn amount<'a>(name: &str, value: &'a str) -> Result<&'a str, LinkError> {
    let (number, unit) = value
        .split_once(' ')
        .ok_or_else(|| LinkError(format!("`{name}` must be a number, a space and a unit")))?;
    if !positive_number(number) {
        return refuse(format!("`{name}` must be a number above zero"));
    }
    symbol(name, unit)?;
    Ok(unit)
}

fn price(name: &str, value: &str) -> Result<(), LinkError> {
    let (number, currency) = value
        .split_once(' ')
        .ok_or_else(|| LinkError(format!("`{name}` must be a number, a space and a currency")))?;
    if !positive_number(number) {
        return refuse(format!("`{name}` must be a number above zero"));
    }
    if currency.is_empty() || !currency.bytes().all(|b| b.is_ascii_alphabetic()) {
        return refuse(format!("`{name}` must name a currency in letters"));
    }
    Ok(())
}

fn inputs(value: &str) -> Result<(), LinkError> {
    let parsed: serde_json::Value = serde_json::from_str(value)
        .map_err(|e| LinkError(format!("`inputs` is not valid JSON: {e}")))?;
    let Some(object) = parsed.as_object() else {
        return refuse("`inputs` must be a JSON object");
    };
    if object.contains_key("return_address") {
        return refuse("`inputs` cannot fill `return_address`");
    }
    json_text(value)?;
    if let Some(receiver) = object.get("receiver") {
        shape(
            "inputs.receiver",
            receiver.as_str().unwrap_or_default(),
            "uhCAk",
        )?;
    }
    Ok(())
}

/// Reads JSON that is known to be valid, for what a parser hides: it keeps the last of a
/// key that repeats in one object, and it rounds a number.
fn json_text(json: &str) -> Result<(), LinkError> {
    // The keys of each open object. An array has none.
    let mut open: Vec<Option<Vec<String>>> = Vec::new();
    let mut at_key = false;
    let mut rest = json;
    while let Some(first) = rest.chars().next() {
        let length = match first {
            '"' => {
                let mut escaped = false;
                let end = rest[1..].find(|c| {
                    let ends = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    ends
                });
                end.map_or(rest.len(), |end| end + 2)
            }
            '{' | '}' | '[' | ']' | ',' | ':' => 1,
            c if c.is_whitespace() => c.len_utf8(),
            _ => rest
                .find(|c: char| c.is_whitespace() || "{}[]:,\"".contains(c))
                .unwrap_or(rest.len()),
        };
        let (token, after) = rest.split_at(length);
        rest = after;
        match first {
            '{' => {
                open.push(Some(Vec::new()));
                at_key = true;
            }
            '[' => open.push(None),
            '}' | ']' => drop(open.pop()),
            ',' => at_key = matches!(open.last(), Some(Some(_))),
            '"' => {
                let read: String = serde_json::from_str(token)
                    .map_err(|e| LinkError(format!("`inputs` is not valid JSON: {e}")))?;
                text("inputs", &read)?;
                if let (true, Some(Some(keys))) = (at_key, open.last_mut()) {
                    if keys.contains(&read) {
                        return refuse(format!("`inputs` has the key `{read}` twice"));
                    }
                    keys.push(read);
                }
                at_key = false;
            }
            '-' | '0'..='9' if !reads_back(token) => {
                return refuse(format!(
                    "`inputs` has the number {token}, which the form would show as another"
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether the nearest double is written with the same digits.
fn reads_back(token: &str) -> bool {
    let Ok(read) = token.parse::<f64>() else {
        return false;
    };
    // Rust and JavaScript both write the shortest digits that read back as the double.
    read.is_finite() && digits_of(token) == digits_of(&format!("{read:e}"))
}

/// A number as its sign, significant digits and the power of ten of the last one.
fn digits_of(number: &str) -> Option<(bool, String, i64)> {
    let (negative, number) = match number.strip_prefix('-') {
        Some(number) => (true, number),
        None => (false, number),
    };
    let (digits, exponent) = number.split_once(['e', 'E']).unwrap_or((number, "0"));
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let digits = format!("{whole}{fraction}");
    let digits = digits.trim_start_matches('0');
    let significant = digits.trim_end_matches('0');
    if significant.is_empty() {
        return Some((false, String::new(), 0));
    }
    let exponent: i64 = exponent.parse().ok()?;
    let dropped = digits.len() - significant.len();
    let power = exponent - fraction.len() as i64 + dropped as i64;
    Some((negative, significant.to_owned(), power))
}

#[cfg(test)]
mod tests;
