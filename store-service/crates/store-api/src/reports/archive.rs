use super::{attachment, invalid_reply, FileInfo, ReportAccess, Result, MAX_ARCHIVE_REPORT_BYTES};
use axum::{body::Body, response::Response};
use std::{
    fs::File,
    io::{Seek, Write},
};
use store_protocol::StoreError;
use store_provider::reports::{Origin, CHUNK};
use tokio::{
    io::AsyncReadExt,
    sync::{mpsc, Semaphore},
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

static TRANSFERS: Semaphore = Semaphore::const_new(4);

enum Part {
    Entry(String),
    Bytes(Vec<u8>),
    Finish,
}

pub(super) async fn download(
    access: &ReportAccess,
    name: &str,
    files: Vec<FileInfo>,
) -> Result<Response> {
    check_archive_size(files.iter().map(|file| file.size_bytes).sum())?;
    let permit = TRANSFERS.try_acquire().map_err(|_| {
        StoreError::new(
            409,
            "store_report_busy",
            "The center is preparing or sending other report ZIPs; retry later",
        )
    })?;
    let (send, receive) = mpsc::channel(2);
    let writer = tokio::task::spawn_blocking(move || {
        let (file, size) = write_archive(receive)?;
        Ok::<_, zip::result::ZipError>((tokio::fs::File::from_std(file), size, permit))
    });
    let mut total_bytes = 0;
    for (index, file) in files.into_iter().enumerate() {
        let mut download = access.open(file.file_id).await?;
        // The Google list describes the storage object. Open describes the decoded
        // or filtered CSV that Read streams. Apple segments retain their original size.
        if matches!(file.origin, Origin::Apple { .. })
            && file.size_bytes != download.info.size_bytes
        {
            return Err(invalid_reply().into());
        }
        total_bytes += download.info.size_bytes;
        check_archive_size(total_bytes)?;
        let entry_name = format!("{:03}-{}", index + 1, download.info.file_name);
        send.send(Part::Entry(entry_name))
            .await
            .map_err(|_| archive_failed())?;
        while let Some(bytes) = download.read().await? {
            send.send(Part::Bytes(bytes))
                .await
                .map_err(|_| archive_failed())?;
        }
    }
    send.send(Part::Finish)
        .await
        .map_err(|_| archive_failed())?;
    let (file, size, permit) = writer
        .await
        .map_err(|_| archive_failed())?
        .map_err(|_| archive_failed())?;
    access.ensure_current_route()?;
    let stream =
        futures_util::stream::try_unfold((file, permit), |(mut file, permit)| async move {
            let mut bytes = vec![0; CHUNK as usize];
            let length = file.read(&mut bytes).await?;
            bytes.truncate(length);
            Ok::<_, std::io::Error>((length > 0).then_some((bytes, (file, permit))))
        });
    Ok(attachment(
        "application/zip",
        name,
        size,
        Body::from_stream(stream),
    ))
}

fn check_archive_size(bytes: u64) -> Result<()> {
    if bytes > MAX_ARCHIVE_REPORT_BYTES {
        return Err(StoreError::new(
            413,
            "store_report_archive_too_large",
            "Report files exceed 256 MiB; list and download the files individually",
        )
        .into());
    }
    Ok(())
}

fn write_archive(mut parts: mpsc::Receiver<Part>) -> zip::result::ZipResult<(File, u64)> {
    // Hold only an anonymous file descriptor, including while sending the finished ZIP.
    let mut archive = ZipWriter::new(tempfile::tempfile()?);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    while let Some(part) = parts.blocking_recv() {
        match part {
            Part::Entry(name) => archive.start_file(name, options)?,
            Part::Bytes(bytes) => archive.write_all(&bytes)?,
            Part::Finish => {
                let mut file = archive.finish()?;
                let size = file.metadata()?.len();
                file.rewind()?;
                return Ok((file, size));
            }
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "Report ZIP was cancelled").into())
}

fn archive_failed() -> StoreError {
    StoreError::new(
        500,
        "store_report_archive_failed",
        "The center could not create the report ZIP",
    )
}
