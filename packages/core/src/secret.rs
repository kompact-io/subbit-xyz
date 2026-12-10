//! Key material that never prints. `Debug` shows `<redacted>` and there is no `Display`,
//! so a `?config` in a log cannot leak it; reading it takes an explicit [`Secret::expose`].
//! Serialization is transparent: wrapping a field changes no stored or wire format, and
//! the field keeps its `#[serde(with = ..)]` (hex) as before.

use core::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &T {
        &self.0
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

// What `hex::serde` and the `hex_bytes` modules need of the field.

impl<T: AsRef<[u8]>> AsRef<[u8]> for Secret<T> {
    fn as_ref(&self) -> &[u8] {
        self.0.as_ref()
    }
}

impl<T: hex::FromHex> hex::FromHex for Secret<T> {
    type Error = T::Error;

    fn from_hex<U: AsRef<[u8]>>(hex: U) -> Result<Self, Self::Error> {
        T::from_hex(hex).map(Self)
    }
}

impl<T: TryFrom<Vec<u8>>> TryFrom<Vec<u8>> for Secret<T> {
    type Error = T::Error;

    fn try_from(bytes: Vec<u8>) -> Result<Self, Self::Error> {
        T::try_from(bytes).map(Self)
    }
}

#[cfg(feature = "serde")]
impl<T: serde::Serialize> serde::Serialize for Secret<T> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

#[cfg(feature = "serde")]
impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for Secret<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        T::deserialize(d).map(Self)
    }
}

impl<C, T: minicbor::Encode<C>> minicbor::Encode<C> for Secret<T> {
    fn encode<W: minicbor::encode::Write>(
        &self,
        e: &mut minicbor::Encoder<W>,
        ctx: &mut C,
    ) -> Result<(), minicbor::encode::Error<W::Error>> {
        self.0.encode(e, ctx)
    }

    fn is_nil(&self) -> bool {
        minicbor::Encode::<C>::is_nil(&self.0)
    }
}

impl<'b, C, T: minicbor::Decode<'b, C>> minicbor::Decode<'b, C> for Secret<T> {
    fn decode(d: &mut minicbor::Decoder<'b>, ctx: &mut C) -> Result<Self, minicbor::decode::Error> {
        T::decode(d, ctx).map(Self)
    }

    fn nil() -> Option<Self> {
        <T as minicbor::Decode<'b, C>>::nil().map(Self)
    }
}

// So the field keeps its `#[cbor(with = "minicbor::bytes")]` as before.

impl<C, T: minicbor::bytes::EncodeBytes<C>> minicbor::bytes::EncodeBytes<C> for Secret<T> {
    fn encode_bytes<W: minicbor::encode::Write>(
        &self,
        e: &mut minicbor::Encoder<W>,
        ctx: &mut C,
    ) -> Result<(), minicbor::encode::Error<W::Error>> {
        self.0.encode_bytes(e, ctx)
    }

    fn is_nil(&self) -> bool {
        minicbor::bytes::EncodeBytes::<C>::is_nil(&self.0)
    }
}

impl<'b, C, T: minicbor::bytes::DecodeBytes<'b, C>> minicbor::bytes::DecodeBytes<'b, C>
    for Secret<T>
{
    fn decode_bytes(
        d: &mut minicbor::Decoder<'b>,
        ctx: &mut C,
    ) -> Result<Self, minicbor::decode::Error> {
        T::decode_bytes(d, ctx).map(Self)
    }

    fn nil() -> Option<Self> {
        <T as minicbor::bytes::DecodeBytes<'b, C>>::nil().map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_the_value() {
        let secret = Secret::new([0xABu8; 32]);
        assert_eq!(format!("{secret:?}"), "<redacted>");
        assert_eq!(format!("{:?}", Some(secret)), "Some(<redacted>)");
    }

    #[test]
    fn cbor_is_transparent() {
        let raw = minicbor::to_vec(7u64).unwrap();
        assert_eq!(minicbor::to_vec(Secret::new(7u64)).unwrap(), raw);
        let back: Secret<u64> = minicbor::decode(&raw).unwrap();
        assert_eq!(*back.expose(), 7);
    }

    #[test]
    fn cbor_bytes_is_transparent() {
        let mut raw = Vec::new();
        minicbor::bytes::encode(&[9u8; 4], &mut minicbor::Encoder::new(&mut raw), &mut ()).unwrap();
        let mut wrapped = Vec::new();
        minicbor::bytes::encode(
            &Secret::new([9u8; 4]),
            &mut minicbor::Encoder::new(&mut wrapped),
            &mut (),
        )
        .unwrap();
        assert_eq!(wrapped, raw);
        let back: Secret<[u8; 4]> =
            minicbor::bytes::decode(&mut minicbor::Decoder::new(&raw), &mut ()).unwrap();
        assert_eq!(*back.expose(), [9; 4]);
    }
}
