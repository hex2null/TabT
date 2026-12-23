//! Enforce collection limits before allocating memory from a session packet.
//! Postcard sequences carry explicit lengths, so reject missing hints too.
use super::{Cell, Grid, HISTORY_BYTES};
use serde::{
    de::{Error, SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use std::{collections::VecDeque, fmt, marker::PhantomData};

pub(super) fn bounded<'de, D, T, const MAX: usize>(de: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Items<T, const N: usize>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for Items<T, N> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            write!(f, "at most {N} elements")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let n = seq
                .size_hint()
                .filter(|n| *n <= N)
                .ok_or_else(|| A::Error::custom("invalid collection length"))?;
            let mut items = Vec::with_capacity(n);
            for _ in 0..n {
                items.push(
                    seq.next_element()?
                        .ok_or_else(|| A::Error::custom("short collection"))?,
                );
            }
            Ok(items)
        }
    }
    de.deserialize_seq(Items::<T, MAX>(PhantomData))
}

#[derive(Deserialize)]
struct Row(#[serde(deserialize_with = "bounded::<_, _, 65535>")] Vec<Cell>);

pub(super) fn history<'de, D: Deserializer<'de>>(de: D) -> Result<VecDeque<Vec<Cell>>, D::Error> {
    struct History;
    impl<'de> Visitor<'de> for History {
        type Value = VecDeque<Vec<Cell>>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("bounded scrollback")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let n = seq
                .size_hint()
                .filter(|n| *n <= 200_000)
                .ok_or_else(|| A::Error::custom("invalid row count"))?;
            let mut rows = VecDeque::with_capacity(n);
            let mut remaining = HISTORY_BYTES;
            for _ in 0..n {
                let Row(row) = seq
                    .next_element()?
                    .ok_or_else(|| A::Error::custom("missing row"))?;
                remaining = remaining
                    .checked_sub(Grid::row_bytes(&row))
                    .ok_or_else(|| A::Error::custom("history exceeds budget"))?;
                rows.push_back(row);
            }
            Ok(rows)
        }
    }
    de.deserialize_seq(History)
}

pub(super) fn text<'de, D: Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let s = <&str>::deserialize(de)?;
    if s.len() > 4096 {
        return Err(D::Error::custom("oversized metadata"));
    }
    Ok(s.to_owned())
}
