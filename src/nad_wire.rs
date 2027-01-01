//! Bounded decoding of native player identities shared by upload and removal.
//! Device and filter UUIDs stay in memory and are excluded from public summaries.
use anyhow::{bail, ensure, Context, Result};
pub(crate) const MAX_BODY: usize = 1024 * 1024;
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SlotIdentity {
    pub(crate) index: u32,
    pub(crate) name: String,
    pub(crate) family: String,
    pub(crate) inputs: u32,
    pub(crate) outputs: u32,
    pub(crate) sections: u32,
    pub(crate) time: u64,
    pub(crate) uuid: Option<(u64, u64)>,
}
pub(crate) enum Value<'a> {
    Varint(u64),
    Fixed32([u8; 4]),
    Fixed64,
    Bytes(&'a [u8]),
}
pub(crate) struct Field<'a> {
    pub(crate) number: u32,
    pub(crate) value: Value<'a>,
}
fn read_varint(bytes: &[u8], position: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = *bytes.get(*position).context("Truncated protobuf varint")?;
        *position += 1;
        ensure!(shift < 63 || byte <= 1, "Protobuf varint overflow");
        value |= u64::from(byte & 127) << shift;
        if byte & 128 == 0 {
            return Ok(value);
        }
    }
    bail!("Invalid protobuf varint")
}
pub(crate) fn fields(bytes: &[u8]) -> Result<Vec<Field<'_>>> {
    ensure!(bytes.len() <= MAX_BODY, "Protobuf body exceeds 1 MiB");
    let mut p = 0;
    let mut result = Vec::new();
    while p < bytes.len() {
        ensure!(result.len() < 256, "Protobuf has too many fields");
        let tag = read_varint(bytes, &mut p)?;
        let number = u32::try_from(tag >> 3)?;
        ensure!(
            number > 0 && number <= 0x1fffffff,
            "Invalid protobuf field number"
        );
        let value = match tag & 7 {
            0 => Value::Varint(read_varint(bytes, &mut p)?),
            1 => {
                let end = p.checked_add(8).context("Field overflow")?;
                ensure!(end <= bytes.len(), "Truncated fixed64");
                p = end;
                Value::Fixed64
            }
            2 => {
                let len = usize::try_from(read_varint(bytes, &mut p)?)?;
                let end = p.checked_add(len).context("Field overflow")?;
                ensure!(end <= bytes.len(), "Truncated protobuf bytes");
                let value = &bytes[p..end];
                p = end;
                Value::Bytes(value)
            }
            5 => {
                let end = p.checked_add(4).context("Field overflow")?;
                let v: [u8; 4] = bytes.get(p..end).context("Truncated fixed32")?.try_into()?;
                p = end;
                Value::Fixed32(v)
            }
            _ => bail!("Unsupported protobuf wire type"),
        };
        result.push(Field { number, value });
    }
    Ok(result)
}
pub(crate) fn one<'a, 'b>(fields: &'b [Field<'a>], number: u32) -> Result<Option<&'b Value<'a>>> {
    let mut values = fields.iter().filter(|f| f.number == number);
    let first = values.next();
    ensure!(values.next().is_none(), "Duplicate singular protobuf field");
    Ok(first.map(|f| &f.value))
}
pub(crate) fn integer(fields: &[Field<'_>], number: u32) -> Result<u64> {
    match one(fields, number)? {
        None => Ok(0),
        Some(Value::Varint(v)) => Ok(*v),
        _ => bail!("Wrong integer wire type"),
    }
}
pub(crate) fn nested<'a>(fields: &[Field<'a>], number: u32) -> Result<Option<&'a [u8]>> {
    match one(fields, number)? {
        None => Ok(None),
        Some(Value::Bytes(v)) => Ok(Some(v)),
        _ => bail!("Wrong nested wire type"),
    }
}
pub(crate) fn text(fields: &[Field<'_>], number: u32) -> Result<String> {
    let value = nested(fields, number)?.unwrap_or(&[]);
    ensure!(value.len() <= 4096, "Slot string exceeds bound");
    Ok(std::str::from_utf8(value)?.into())
}
pub(crate) fn slot_identity(bytes: &[u8]) -> Result<SlotIdentity> {
    let f = fields(bytes)?;
    let index = u32::try_from(integer(&f, 1)?)?;
    let inputs = u32::try_from(integer(&f, 4)?)?;
    let outputs = u32::try_from(integer(&f, 5)?)?;
    let sections = u32::try_from(integer(&f, 9)?)?;
    ensure!(
        index < 16 && inputs <= 64 && outputs <= 64 && sections <= 16,
        "Slot fields exceed inspected metadata bounds"
    );
    let time = integer(&f, 10)?;
    ensure!(
        time <= i64::MAX as u64,
        "Negative/overflowing creation time"
    );
    let uuid = if let Some(raw) = nested(&f, 11)? {
        let f = fields(raw)?;
        let pair = (integer(&f, 1)?, integer(&f, 2)?);
        if pair == (0, 0) {
            None
        } else {
            Some(pair)
        }
    } else {
        None
    };
    Ok(SlotIdentity {
        index,
        name: text(&f, 2)?,
        family: text(&f, 3)?,
        inputs,
        outputs,
        sections,
        time,
        uuid,
    })
}
