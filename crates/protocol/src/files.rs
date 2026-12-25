//! The same file framing and verification on the sender, receiver, Worker and restore path.
//! No paths, network access or mutable state other than the running hash.

use base64::prelude::*;
use sha2::{Digest, Sha256};
use war_core::{Attachment, DomainError, Result, limits};

pub const PART_BYTES: usize = 512 * 1024;
pub const MAX_PARTS: u32 = limits::ATTACHMENT_BYTES.div_ceil(PART_BYTES as u32);

pub fn part_count(bytes: u32) -> u32 {
    bytes.div_ceil(PART_BYTES as u32).max(1)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut text, "{byte:02x}").unwrap();
    }
    text
}

pub fn hash(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub fn encode(bytes: &[u8]) -> String {
    BASE64_STANDARD.encode(bytes)
}

pub fn decode(index: u32, data: &str) -> Result<Vec<u8>> {
    if index >= MAX_PARTS || data.len() > PART_BYTES.div_ceil(3) * 4 {
        return Err(DomainError::invalid("file part out of bounds"));
    }
    let bytes = BASE64_STANDARD
        .decode(data)
        .map_err(|_| DomainError::invalid("invalid file encoding"))?;
    if bytes.len() > PART_BYTES || (index > 0 && bytes.is_empty()) {
        return Err(DomainError::invalid("invalid file part size"));
    }
    Ok(bytes)
}

/// Checks an ordered stream and yields each decoded chunk. Empty files have one empty part.
pub struct Verifier<'a> {
    file: &'a Attachment,
    next: u32,
    hash: Sha256,
}

impl<'a> Verifier<'a> {
    pub fn new(file: &'a Attachment) -> Result<Self> {
        file.validate()?;
        Ok(Self {
            file,
            next: 0,
            hash: Sha256::new(),
        })
    }

    pub fn push(&mut self, index: u32, data: &str) -> Result<Vec<u8>> {
        if index != self.next || index >= part_count(self.file.bytes) {
            return Err(DomainError::invalid("missing or extra file part"));
        }
        let bytes = decode(index, data)?;
        let left = self.file.bytes as usize - index as usize * PART_BYTES;
        if bytes.len() != left.min(PART_BYTES) {
            return Err(DomainError::invalid(
                "file part does not match the declared size",
            ));
        }
        self.hash.update(&bytes);
        self.next += 1;
        Ok(bytes)
    }

    pub fn finish(self) -> Result<()> {
        if self.next != part_count(self.file.bytes)
            || hex(&self.hash.finalize()) != self.file.sha256
        {
            return Err(DomainError::invalid(
                "file is incomplete or its checksum does not match",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_partial_complete_and_maximum_files_round_trip() {
        for bytes in [
            0,
            1,
            PART_BYTES - 1,
            PART_BYTES,
            PART_BYTES + 1,
            limits::ATTACHMENT_BYTES as usize,
        ] {
            let data = vec![47; bytes];
            let file = Attachment {
                name: "proof.pdf".into(),
                bytes: bytes as u32,
                sha256: hash(&data),
            };
            let mut check = Verifier::new(&file).unwrap();
            assert!(check.push(1, "YQ==").is_err());
            for index in 0..part_count(file.bytes) {
                let offset = index as usize * PART_BYTES;
                let slice = &data[offset..bytes.min(offset + PART_BYTES)];
                let encoded = encode(slice);
                assert!(check.push(index, "xxx").is_err());
                assert_eq!(check.push(index, &encoded).unwrap().len(), slice.len());
                assert!(check.push(index, &encoded).is_err());
            }
            assert!(check.push(part_count(file.bytes), "YQ==").is_err());
            check.finish().unwrap();
        }
    }
}
