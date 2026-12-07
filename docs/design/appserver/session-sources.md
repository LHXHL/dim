# Session sources (#2511)

A client reopening a Session can list committed user uploads and file-backed tool images on a branch. The Attachments Session instance registers `session.sources` with `sessionMethods` alongside its `attachment.read` byte reader. Clients ask `session.methods` for the selected Session and enable typed uploads when it lists `session.sources`.

## Request and pagination

```json
{"sessionId":"s1","branchId":"main","limit":10}
```

`sessionId` and `branchId` are required. The optional `limit` ranges from 1 to 50 and defaults to 50. The first page fixes `through` to the live branch's dispatched sequence or the ended branch's fixed head. The caller can supply an earlier `through`. A continuation request passes the returned `next` as `after` with the same Session and branch. Its optional `through` must match the original cutoff. The opaque cursor carries the cutoff, event position and block offset, so a new connection can continue a partially returned event.

```json
{
  "sessionId": "s1", "branchId": "main", "through": 123,
  "items": [{
    "kind": "user_attachment", "eventId": "input-12", "sequence": 12,
    "createdAt": 1780061303127, "ordinal": 0, "name": "notes.txt",
    "mediaType": "text/plain", "size": 12, "fileId": "file-1",
    "read": {"method":"attachment.read","sessionId":"s1","fileId":"file-1","offset":0}
  }],
  "next": "opaque-cursor", "done": false
}
```

Items are newest event first, then original block order. Each call reads a window of 512 sequence positions plus one preceding position, loads up to 16 matching facts plus one lookbehind row, and checks ownership of up to 50 file references. Sparse pages can have zero items and a `next`. Continue until `done` is true. A file must still be readable in its originating Session. `size` is its byte count. `attachment.read` returns a base64 chunk and `eof`. For more bytes, advance `offset` by the number of decoded bytes. A `generated_media` item includes the `callId` of its result within the originating `step/tool-result` batch. Its `ordinal` counts blocks across the batch. For `user_attachment`, `ordinal` is the index in `user.content` and `eventId` identifies `input/message`.

## Committed representation and compatibility

Ordinary file uploads and long pastes submit an explicit `attachment` block with the original display `text`, `fileId`, `name`, optional `mediaType`, and `bytes`. Admission verifies Session ownership through `SessionFiles.size`. In native format v57, a committed `input/message` retains the existing text block. The same atomic batch places `attachments/referenced` immediately before the input, carrying its final `inputId` and the `{blockIndex,fileId,name,mediaType?,bytes}` records. An idempotent submission returns the original input. Input admission and the write of its provenance succeed or fail together. An unadopted steer candidate is excluded. Once adopted, its input has the same representation as any other input.

File-backed images use the existing `ImageSource.fileId`. `ToolResult.content` accepts a string or a list of text and image blocks, as in v57. Only user inputs can carry the `attachment` block. A tool result contributes a source only for a file-backed image in its committed content blocks. `structuredContent`, arbitrary Markdown paths, inline images and opaque blob IDs supply no Session file identity. Hand-written text resembling an upload keeps its meaning as ordinary text. A `modality` tool result names its task and result files in both its text and its `structuredContent`; the files become Session files only when the client imports them by task id and name through the Web entry's `modality-results` route, which reads the bytes from Modality's store and imports them as an ordinary Session attachment.

Existing clients, including protocol v4 clients, receive familiar text in submit receipts, history and live input events. Images keep their existing wire shape. A client connected to an older daemon uses its existing text submission when the Session method is absent. An unsent draft can retain its typed block locally. A client that only receives the historical display text during withdrawal and resubmits it creates a text input. The authoritative reference still belongs to the original input and remains readable through this method.

For the queue's immediate Steer action, clients that discover `session.sources` pass `session.input.withdraw {sessionId, branchId, inputId, steerSequence}`. The sequence comes from the original input's live event or the reconnected pending view. The owner checks that the specified branch position matches the input ID, reads at most that input and its preceding position, and restores ordinary attachments from the matching companion. It checks Session ownership and byte counts before submitting the withdrawal. Queue acceptance still decides whether the input is held. `steerSequence` and an explicitly supplied replacement `steer` are mutually exclusive. Explicit replacements retain exactly the content sent, including a plain text block whose display happens to equal the original. Older daemons receive the existing `steer` payload.

## Ownership and rules

Attachments owns the query and its Session-scoped `SessionFiles` checks. `TimelineTree` supplies the branch cutoff and bounded history read, including ended lines. The App Server supplies the existing Session-method discovery, authorization, lifecycle and routing. An installation without Attachments omits the method from its Session directory.

- Design rules §4.1–5 and §4.9. Input admission writes the attachment fact in the input's own Timeline batch. Reading is a projection and writes no events.
- §4.6–8 and §1. Existing input and tool content retain their model-visible form. The Timeline owner supplies the dispatched cutoff. The Attachments instance supplies source discovery and byte access.
- ADR 002 D1–D5. The existing Session capability declares its dependencies and JSON method through `sessionMethods`; the transport has no source-specific route.

## Ablation review

A single Session method covers uploads and tool media using one cursor and one byte reader. The v57 companion eliminates per-connection event conversion and extra hello feature negotiation. The adjacent fact and final input ID support a bounded lookup across page boundaries. The query needs neither a persistent index nor a client-side history scan.
