use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Utc};
use std::{collections::HashMap, fmt, str::FromStr};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Lsn(u64);

impl FromStr for Lsn {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        let (high, low) = value.split_once('/').context("invalid WAL position")?;
        Ok(Self(
            (u64::from(u32::from_str_radix(high, 16)?) << 32)
                | u64::from(u32::from_str_radix(low, 16)?),
        ))
    }
}

impl fmt::Display for Lsn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:X}/{:X}", self.0 >> 32, self.0 as u32)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Change {
    Item { org: Uuid, id: Uuid },
    Allocation { org: Uuid, id: Uuid },
    Settlement { org: Uuid, id: Uuid, status: String },
    Heartbeat(Uuid),
}

#[derive(Debug)]
pub(super) struct Commit {
    pub at: DateTime<Utc>,
    pub end: Lsn,
    pub changes: Vec<Change>,
}

#[derive(Clone, Copy)]
enum Relation {
    Items,
    Allocations,
    Settlements,
    Heartbeats,
}

impl Relation {
    fn parse(schema: &str, name: &str, columns: &[&str]) -> Result<Self> {
        ensure!(schema == "public", "unexpected history publication schema");
        match (name, columns) {
            ("clearing_item", ["org_id", "id"]) => Ok(Self::Items),
            ("allocation", ["org_id", "id"]) => Ok(Self::Allocations),
            ("settlement", ["org_id", "id", "status"]) => Ok(Self::Settlements),
            ("finance_history_heartbeat", ["id"]) => Ok(Self::Heartbeats),
            _ => bail!("unexpected history publication table or column list"),
        }
    }

    fn change(self, fields: &[Option<&str>]) -> Result<Change> {
        match (self, fields) {
            (Self::Heartbeats, [Some(id)]) => Ok(Change::Heartbeat(id.parse()?)),
            (Self::Items, [Some(org), Some(id)]) => Ok(Change::Item {
                org: org.parse()?,
                id: id.parse()?,
            }),
            (Self::Allocations, [Some(org), Some(id)]) => Ok(Change::Allocation {
                org: org.parse()?,
                id: id.parse()?,
            }),
            (Self::Settlements, [Some(org), Some(id), Some(status)]) => Ok(Change::Settlement {
                org: org.parse()?,
                id: id.parse()?,
                status: (*status).to_owned(),
            }),
            _ => bail!("unexpected history row layout"),
        }
    }
}

struct Message<'a>(&'a [u8]);

impl<'a> Message<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let (head, tail) = self
            .0
            .split_at_checked(count)
            .context("truncated pgoutput message")?;
        self.0 = tail;
        Ok(head)
    }

    fn number<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.bytes(N)?.try_into().expect("checked message length"))
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.number::<1>()?[0])
    }

    fn string(&mut self) -> Result<&'a str> {
        let end = self
            .0
            .iter()
            .position(|byte| *byte == 0)
            .context("unterminated pgoutput string")?;
        let text = str::from_utf8(self.bytes(end)?)?;
        self.byte()?;
        Ok(text)
    }

    fn tuple(&mut self) -> Result<Vec<Option<&'a str>>> {
        let count = u16::from_be_bytes(self.number()?);
        (0..count)
            .map(|_| match self.byte()? {
                b'n' | b'u' => Ok(None),
                b't' => {
                    let length = u32::from_be_bytes(self.number()?) as usize;
                    Ok(Some(str::from_utf8(self.bytes(length)?)?))
                }
                _ => bail!("unexpected pgoutput tuple encoding"),
            })
            .collect()
    }
}

#[derive(Default)]
pub(super) struct Decoder {
    relations: HashMap<u32, Relation>,
    transaction: Option<(Lsn, i64, Vec<Change>)>,
}

impl Decoder {
    pub fn read(&mut self, bytes: &[u8]) -> Result<Option<Commit>> {
        let mut input = Message(bytes);
        let commit = match input.byte()? {
            b'B' => {
                ensure!(self.transaction.is_none(), "nested pgoutput transaction");
                let final_lsn = Lsn(u64::from_be_bytes(input.number()?));
                let commit_time = i64::from_be_bytes(input.number()?);
                input.bytes(4)?; // xid
                self.transaction = Some((final_lsn, commit_time, Vec::new()));
                None
            }
            b'R' => {
                let id = u32::from_be_bytes(input.number()?);
                let schema = input.string()?;
                let name = input.string()?;
                input.byte()?; // replica identity
                let count = u16::from_be_bytes(input.number()?);
                let mut columns = Vec::with_capacity(count.into());
                for _ in 0..count {
                    input.byte()?; // flags
                    columns.push(input.string()?);
                    input.bytes(8)?; // type OID and modifier
                }
                self.relations
                    .insert(id, Relation::parse(schema, name, &columns)?);
                None
            }
            kind @ (b'I' | b'U') => {
                let relation = u32::from_be_bytes(input.number()?);
                let relation = *self
                    .relations
                    .get(&relation)
                    .context("missing pgoutput relation")?;
                ensure!(
                    kind == b'I' || matches!(relation, Relation::Settlements),
                    "unexpected history update"
                );
                let mut marker = input.byte()?;
                if kind == b'U' && matches!(marker, b'K' | b'O') {
                    input.tuple()?;
                    marker = input.byte()?;
                }
                ensure!(marker == b'N', "missing new pgoutput tuple");
                let entry = relation.change(&input.tuple()?)?;
                self.transaction
                    .as_mut()
                    .context("history row outside a transaction")?
                    .2
                    .push(entry);
                None
            }
            b'C' => {
                let (begin_lsn, begin_time, changes) = self
                    .transaction
                    .take()
                    .context("pgoutput commit without begin")?;
                ensure!(input.byte()? == 0, "unexpected pgoutput commit flags");
                let commit_lsn = Lsn(u64::from_be_bytes(input.number()?));
                let end = Lsn(u64::from_be_bytes(input.number()?));
                let micros = i64::from_be_bytes(input.number()?);
                ensure!(
                    commit_lsn == begin_lsn && end > commit_lsn && micros == begin_time,
                    "pgoutput commit does not match begin"
                );
                let at = micros
                    .checked_add(946_684_800_000_000)
                    .and_then(DateTime::from_timestamp_micros)
                    .context("pgoutput commit timestamp out of range")?;
                Some(Commit { at, end, changes })
            }
            _ => bail!("unsupported pgoutput message in finance history"),
        };
        ensure!(input.0.is_empty(), "trailing bytes in pgoutput message");
        Ok(commit)
    }

    pub fn finish(self) -> Result<()> {
        ensure!(
            self.transaction.is_none(),
            "incomplete pgoutput transaction"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commits_use_postgres_time_and_the_end_position() {
        let mut begin = vec![b'B'];
        begin.extend(32_u64.to_be_bytes());
        begin.extend(1_234_i64.to_be_bytes());
        begin.extend(7_u32.to_be_bytes());
        let mut commit = vec![b'C', 0];
        commit.extend(32_u64.to_be_bytes());
        commit.extend(64_u64.to_be_bytes());
        commit.extend(1_234_i64.to_be_bytes());
        let mut decoder = Decoder::default();
        assert!(decoder.read(&begin).unwrap().is_none());
        let recorded = decoder.read(&commit).unwrap().unwrap();
        assert_eq!(recorded.end.to_string(), "0/40");
        assert_eq!(recorded.at.timestamp_micros(), 946_684_800_001_234);
        decoder.finish().unwrap();

        let mut decoder = Decoder::default();
        decoder.read(&begin).unwrap();
        commit[9] ^= 1;
        assert!(decoder.read(&commit).is_err());
    }
}
