use super::{busy, reports};
use flate2::read::MultiGzDecoder;
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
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

pub(super) fn clicks_by_language(
    source: File,
    language: Option<&str>,
    cache_space: u64,
) -> Result<(File, u64), StoreError> {
    let decoded = encoding_rs_io::DecodeReaderBytesBuilder::new()
        .utf8_passthru(true)
        .build(source);
    let mut reader = csv::Reader::from_reader(decoded);
    let invalid_clicks = || {
        StoreError::new(
            502,
            "google_clicks_invalid_csv",
            "Expected a Google Play CSV with a language column and clicks or click-through rate",
        )
    };
    let headers = reader.headers().map_err(|_| invalid_clicks())?.clone();
    let mut language_column = None;
    let mut has_clicks = false;
    for (index, header) in headers.iter().enumerate() {
        let field: String = header
            .bytes()
            .filter(u8::is_ascii_alphanumeric)
            .map(|byte| char::from(byte.to_ascii_lowercase()))
            .collect();
        match field.as_str() {
            "language" | "devicelanguage" | "userlanguage" | "languagecode" | "locale" => {
                if language_column.replace(index).is_some() {
                    return Err(invalid_clicks());
                }
            }
            "clicks"
            | "installclicks"
            | "openclicks"
            | "preregistrationclicks"
            | "uniqueuserinstallclicks"
            | "uniqueuseropenclicks"
            | "uniqueuserpreregistrationclicks"
            | "ctr"
            | "clickthroughrate" => has_clicks = true,
            _ => {}
        }
    }
    let language_column = language_column
        .filter(|_| has_clicks)
        .ok_or_else(invalid_clicks)?;
    let temp = tempfile::tempfile().map_err(|_| reports::local_error())?;
    let mut output = BoundedOutput {
        file: temp,
        remaining: cache_space.min(reports::MAX_FILE),
    };
    let map_output_error = |error: io::Error| {
        if error.kind() != io::ErrorKind::FileTooLarge {
            reports::local_error()
        } else if cache_space < reports::MAX_FILE {
            busy()
        } else {
            StoreError::new(
                413,
                "store_report_file_too_large",
                "Google Play clicks CSV exceeds 128 MiB",
            )
        }
    };
    let map_write = |error: csv::Error| match error.into_kind() {
        csv::ErrorKind::Io(error) => map_output_error(error),
        _ => invalid_clicks(),
    };
    {
        let mut writer = csv::Writer::from_writer(&mut output);
        writer.write_record(&headers).map_err(map_write)?;
        for record in reader.records() {
            let record = record.map_err(|_| invalid_clicks())?;
            if language
                .is_none_or(|language| record[language_column].trim().to_lowercase() == language)
            {
                writer.write_record(&record).map_err(map_write)?;
            }
        }
        writer.flush().map_err(map_output_error)?;
    }
    let size = output
        .file
        .stream_position()
        .map_err(|_| reports::local_error())?;
    output.file.rewind().map_err(|_| reports::local_error())?;
    Ok((output.file, size))
}

struct BoundedOutput {
    file: File,
    remaining: u64,
}

impl Write for BoundedOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let written = self.file.write(bytes)?;
        self.remaining -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};

    #[test]
    fn clicks_filters_utf16_csv_and_rejects_legacy_report() {
        let sample = "Date,Device language,Unique user install clicks,Note\r\n2026-11-01,en-US,12,\"a,b\"\r\n2026-11-01,ja-JP,9,test\r\n";
        let encoded: Vec<_> = [0xff, 0xfe]
            .into_iter()
            .chain(sample.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        let mut source = tempfile::tempfile().unwrap();
        source.write_all(&encoded).unwrap();
        source.rewind().unwrap();
        let (mut output, size) = clicks_by_language(source, Some("en-us"), 1024).unwrap();
        let mut body = String::new();
        output.read_to_string(&mut body).unwrap();
        assert_eq!(size, body.len() as u64);
        assert_eq!(
            body,
            "Date,Device language,Unique user install clicks,Note\n2026-11-01,en-US,12,\"a,b\"\n"
        );

        let mut legacy = tempfile::tempfile().unwrap();
        legacy
            .write_all(b"Language,Store listing acquisitions\nen-US,10\n")
            .unwrap();
        legacy.rewind().unwrap();
        let error = clicks_by_language(legacy, None, 1024).unwrap_err();
        assert_eq!(error.code, "google_clicks_invalid_csv");
    }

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
