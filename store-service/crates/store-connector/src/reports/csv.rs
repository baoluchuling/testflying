use super::{busy, reports};
use flate2::read::MultiGzDecoder;
use std::{
    fs::File,
    io::{Read, Seek, Write},
};
use store_protocol::StoreError;

pub(super) fn normalize(
    mut source: File,
    source_size: u64,
    cache_space: u64,
) -> Result<(File, u64), StoreError> {
    source.rewind().map_err(|_| reports::local_error())?;
    if source_size < 2 {
        return Ok((source, source_size));
    }
    let mut signature = [0; 2];
    source
        .read_exact(&mut signature)
        .map_err(|_| reports::local_error())?;
    source.rewind().map_err(|_| reports::local_error())?;
    if signature != [0x1f, 0x8b] {
        return Ok((source, source_size));
    }

    let mut output = tempfile::tempfile().map_err(|_| reports::local_error())?;
    let size = decode(source, &mut output, cache_space)?;
    output.rewind().map_err(|_| reports::local_error())?;
    Ok((output, size))
}

fn decode(source: impl Read, mut output: impl Write, cache_space: u64) -> Result<u64, StoreError> {
    let mut decoder = MultiGzDecoder::new(source);
    let mut buffer = [0; 32 * 1024];
    let mut size = 0;
    loop {
        let length = decoder.read(&mut buffer).map_err(|_| invalid_csv())?;
        if length == 0 {
            return if size == 0 {
                Err(invalid_csv())
            } else {
                Ok(size)
            };
        }
        size += length as u64;
        if size > cache_space.min(reports::MAX_FILE) {
            return Err(if cache_space < reports::MAX_FILE {
                busy()
            } else {
                StoreError::new(
                    413,
                    "store_report_file_too_large",
                    "The decompressed Google Play report exceeds 128 MiB",
                )
            });
        }
        output
            .write_all(&buffer[..length])
            .map_err(|_| reports::local_error())?;
    }
}

fn invalid_csv() -> StoreError {
    StoreError::new(
        502,
        "store_report_invalid_csv",
        "The compressed Google Play report is empty or could not be decompressed",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut compressed = GzEncoder::new(Vec::new(), Compression::default());
        compressed.write_all(bytes).unwrap();
        compressed.finish().unwrap()
    }

    #[test]
    fn plain_csv_retains_its_bytes_and_position() {
        let bytes = "\u{feff}Date,Count\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        let size = bytes.len() as u64;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&bytes).unwrap();
        let (mut file, normalized_size) = normalize(file, size, size).unwrap();
        let mut output = Vec::new();
        file.read_to_end(&mut output).unwrap();
        assert_eq!(normalized_size, size);
        assert_eq!(output, bytes);
    }

    #[test]
    fn validates_all_gzip_members_and_bounds_expansion() {
        let expected = b"Date,Count\n2026-11-01,2\n";
        let mut compressed = gzip(&expected[..11]);
        compressed.extend(gzip(&expected[11..]));
        let limit = expected.len() as u64;
        let mut actual = Vec::new();
        assert_eq!(
            decode(compressed.as_slice(), &mut actual, limit).unwrap(),
            limit
        );
        assert_eq!(actual.as_slice(), expected);
        let error = decode(compressed.as_slice(), std::io::sink(), limit - 1).unwrap_err();
        assert_eq!(error.code, "store_report_busy");
        let crc = compressed.len() - 8;
        compressed[crc] ^= 1;
        let error = decode(compressed.as_slice(), std::io::sink(), limit).unwrap_err();
        assert_eq!(error.code, "store_report_invalid_csv");
    }
}
