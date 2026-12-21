from enum import Enum
from typing import Any

class MCAPCompression(Enum):
    """
    Compression options for content in an MCAP file.
    """

    Zstd = 0
    Lz4 = 1

class MCAPWriteOptions:
    """
    Options for the MCAP writer.

    :param compression: Specifies the compression that should be used on chunks. Defaults to Zstd.
        Pass `None` to disable compression.
    :param profile: Specifies the profile that should be written to the MCAP Header record.
    :param chunk_size: Specifies the target uncompressed size of each chunk. Pass `None` to disable
        the chunk size limit.
    :param use_chunks: Specifies whether to use chunks for storing messages.
    :param emit_statistics: Specifies whether to write a statistics record in the summary section.
    :param emit_summary_offsets: Specifies whether to write summary offset records.
    :param emit_message_indexes: Specifies whether to write message index records after each chunk.
    :param emit_chunk_indexes: Specifies whether to write chunk index records in the summary
        section.
    :param disable_seeking: Specifies whether to disable seeking backwards/forwards when writing.
        Use this when writing to a non-seekable file-like object (e.g. a wrapped pipe or network
        socket). The seek() implementation must still support `seek(0, SEEK_CUR)` and
        `seek(current_position, SEEK_SET)`.
    :param repeat_channels: Specifies whether to repeat each channel record from the data section
        in the summary section.
    :param repeat_schemas: Specifies whether to repeat each schema record from the data section in
        the summary section.
    :param calculate_chunk_crcs: Specifies whether to calculate and write CRCs for chunk records.
    :param calculate_data_section_crc: Specifies whether to calculate and write a data section CRC
        into the DataEnd record.
    :param calculate_summary_section_crc: Specifies whether to calculate and write a summary section
        CRC into the Footer record.
    :param calculate_attachment_crcs: Specifies whether to calculate and write CRCs for attachment
        records.
    :param compression_level: Specifies the compression level to use. 0 means use the compressor
        default.
    :param compression_threads: Specifies how many threads to use for zstd compression. None uses
        the number of physical CPUs. 0 disables multithreaded compression.
    """

    def __init__(
        self,
        *,
        compression: MCAPCompression | None = MCAPCompression.Zstd,
        profile: str | None = None,
        chunk_size: int | None = 1048576,
        use_chunks: bool = True,
        emit_statistics: bool = True,
        emit_summary_offsets: bool = True,
        emit_message_indexes: bool = True,
        emit_chunk_indexes: bool = True,
        disable_seeking: bool = False,
        repeat_channels: bool = True,
        repeat_schemas: bool = True,
        calculate_chunk_crcs: bool = True,
        calculate_data_section_crc: bool = True,
        calculate_summary_section_crc: bool = True,
        calculate_attachment_crcs: bool = True,
        compression_level: int = 0,
        compression_threads: int | None = None,
    ) -> None: ...

class MCAPWriter:
    """
    A writer for logging messages to an MCAP file.

    Obtain an instance by calling :py:func:`open_mcap`.

    This class may be used as a context manager, in which case the writer will
    be closed when you exit the context.

    If the writer is not closed by the time it is garbage collected, it will be
    closed automatically, and any errors will be logged.
    """

    def __init__(
        self,
        *,
        allow_overwrite: bool | None = False,
        writer_options: MCAPWriteOptions | None = None,
    ) -> None: ...
    def __enter__(self) -> "MCAPWriter": ...
    def __exit__(self, exc_type: Any, exc_value: Any, traceback: Any) -> None: ...
    def close(self) -> None:
        """
        Close the writer explicitly.

        You may call this to explicitly close the writer. Note that the writer
        will be automatically closed when it is garbage-collected, or when
        exiting the context manager.
        """
        ...

    def flush(self) -> None:
        """
        Finishes the current chunk (if any) and flushes the underlying writer.

        A chunk that is still open when the process dies can't be read back, so call this
        periodically to limit how much a crash can lose. It does not sync the file to disk.

        Note that compression ratios tend to improve over the lifetime of a chunk, so
        flushing frequently with chunked output may reduce overall compression.
        """
        ...

    def write_metadata(self, name: str, metadata: dict[str, str]) -> None:
        """
        Write metadata to the MCAP file.

        Metadata consists of key-value string pairs associated with a name.
        If the metadata dictionary is empty, this method does nothing.

        :param name: Name identifier for this metadata record
        :param metadata: Dictionary of key-value pairs to store
        """
        ...

    def attach(
        self,
        *,
        log_time: int,
        create_time: int,
        name: str,
        media_type: str,
        data: bytes,
    ) -> None:
        """
        Write an attachment to the MCAP file.

        Attachments are arbitrary binary data that can be stored alongside messages.
        Common uses include storing configuration files, calibration data, or other
        reference material related to the recording.

        :param log_time: Time at which the attachment was logged, in nanoseconds since epoch.
        :param create_time: Time at which the attachment data was created, in nanoseconds since epoch.
        :param name: Name of the attachment (e.g., "config.json").
        :param media_type: MIME type of the attachment (e.g., "application/json").
        :param data: Binary content of the attachment.
        """
        ...
