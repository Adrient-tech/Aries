//! AV1 RTP depacketizer (AV1 RTP payload format, aggregation header
//! `Z Y W W N - - -`). The `rtp` crate only ships an AV1 payloader, so the
//! receive side is written here. Output is a temporal unit in the
//! low-overhead OBU format with size fields, which FFmpeg's AV1 decoders read.

#[derive(Default)]
pub struct Av1Depacketizer {
    /// An OBU that continues in the next packet.
    pending: Vec<u8>,
    unit: Vec<u8>,
}

fn read_leb128(data: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0usize;
    for (index, byte) in data.iter().take(8).enumerate() {
        value |= usize::from(byte & 0x7f) << (index * 7);
        if byte & 0x80 == 0 {
            return Some((value, index + 1));
        }
    }
    None
}

fn write_leb128(mut value: usize, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

impl Av1Depacketizer {
    /// Adds one RTP payload. Call [`Av1Depacketizer::take_unit`] when the RTP marker bit is set.
    pub fn push(&mut self, payload: &[u8]) {
        let Some((&header, mut rest)) = payload.split_first() else {
            return;
        };
        let continues_previous = header & 0x80 != 0; // Z
        let continues_next = header & 0x40 != 0; // Y
        let count = usize::from((header >> 4) & 0x03); // W; 0 means every element is length-prefixed

        let mut elements: Vec<&[u8]> = Vec::new();
        if count == 0 {
            while !rest.is_empty() {
                let Some((length, used)) = read_leb128(rest) else { return };
                rest = &rest[used..];
                if length > rest.len() {
                    return;
                }
                elements.push(&rest[..length]);
                rest = &rest[length..];
            }
        } else {
            for index in 0..count {
                if index == count - 1 {
                    elements.push(rest);
                    break;
                }
                let Some((length, used)) = read_leb128(rest) else { return };
                rest = &rest[used..];
                if length > rest.len() {
                    return;
                }
                elements.push(&rest[..length]);
                rest = &rest[length..];
            }
        }

        let last = elements.len().saturating_sub(1);
        for (index, element) in elements.iter().enumerate() {
            if index == 0 && continues_previous {
                if self.pending.is_empty() {
                    continue; // the first fragment was lost
                }
                self.pending.extend_from_slice(element);
            } else {
                self.pending.clear();
                self.pending.extend_from_slice(element);
            }
            if index == last && continues_next {
                continue;
            }
            let obu = std::mem::take(&mut self.pending);
            self.finish_obu(&obu);
        }
    }

    /// Writes an OBU with `obu_has_size_field` set.
    fn finish_obu(&mut self, obu: &[u8]) {
        let Some(&header) = obu.first() else { return };
        let obu_type = (header >> 3) & 0x0f;
        if obu_type == 2 {
            return; // temporal delimiter: the decoder does not need it
        }
        if header & 0x02 != 0 {
            self.unit.extend_from_slice(obu);
            return;
        }
        let header_len = if header & 0x04 != 0 { 2 } else { 1 };
        if obu.len() < header_len {
            return;
        }
        self.unit.push(header | 0x02);
        if header_len == 2 {
            self.unit.push(obu[1]);
        }
        write_leb128(obu.len() - header_len, &mut self.unit);
        self.unit.extend_from_slice(&obu[header_len..]);
    }

    pub fn take_unit(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.unit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_size_field_to_a_whole_obu() {
        let mut depacketizer = Av1Depacketizer::default();
        // W=1: one element without a length prefix; OBU header 0x30 = padding... use type 6 (frame), no size field.
        let obu = [6 << 3, 0xaa, 0xbb];
        let mut payload = vec![0x10];
        payload.extend_from_slice(&obu);
        depacketizer.push(&payload);
        let unit = depacketizer.take_unit();
        assert_eq!(unit, vec![(6 << 3) | 0x02, 2, 0xaa, 0xbb]);
    }

    #[test]
    fn joins_fragments() {
        let mut depacketizer = Av1Depacketizer::default();
        depacketizer.push(&[0x50, 6 << 3, 1, 2]); // W=1, Y=1: continues
        depacketizer.push(&[0x90, 3, 4]); // Z=1, W=1: ends
        assert_eq!(depacketizer.take_unit(), vec![(6 << 3) | 0x02, 4, 1, 2, 3, 4]);
    }
}
