use crate::{Fact, unix_millis};
pub use dim_agent_types::portable::{
    MAX_PORTABLE_ARCHIVE_BYTES, MAX_PORTABLE_EVENT_BYTES, PORTABLE_ARCHIVE_VERSION,
    PortableArchiveError, PortableExportMetadata, PortableSessionArchive, build_portable_archive,
    build_portable_archive_from_chain, encoded_archive_len, portable_provenance_event,
    sanitize_portable_chain, sanitize_portable_events, validate_portable_archive,
    validate_title_str,
};

pub fn portable_import_facts(
    archive: &PortableSessionArchive,
) -> Result<Vec<Fact>, PortableArchiveError> {
    portable_import_facts_at(archive, unix_millis())
}

pub fn portable_import_facts_at(
    archive: &PortableSessionArchive,
    now: u64,
) -> Result<Vec<Fact>, PortableArchiveError> {
    validate_portable_archive(archive)?;
    let provenance_event =
        portable_provenance_event(archive, uuid::Uuid::now_v7().to_string(), now)?;
    let provenance_seq = provenance_event.sequence;
    let mut facts = Vec::with_capacity(archive.events.len() + 1);
    for event in &archive.events {
        facts.push(Fact {
            batch_end: event.sequence,
            event: event.clone(),
        });
    }
    facts.push(Fact {
        event: provenance_event,
        batch_end: provenance_seq,
    });
    Ok(facts)
}
