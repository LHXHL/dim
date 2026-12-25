package main

import (
	"encoding/json"
	"slices"
	"unicode/utf8"
)

const (
	mobilePartBytes    = 160 << 10
	mobileRowNotice    = "\n\n[Message truncated; full content is available on the host.]"
	mobileThinkingNote = "\n\n[Thinking truncated; full content is available on the host.]"
)

var mobileToolContent, _ = json.Marshal("Additional tool output is available on the host.")

func fitMobileRow(row mobileMessage) (mobileMessage, []byte, error) {
	if wire, err := json.Marshal(row); err != nil {
		return row, nil, errMobileHistoryIncomplete
	} else if len(wire)+1 <= mobileReplyBytes {
		return row, wire, nil
	}
	row.Parts = slices.Clone(row.Parts)
	var kept []mobilePart
	for i := range row.Parts {
		part := &row.Parts[i]
		part.Text = mobileBounded(part.Text, mobileRowNotice)
		part.Thinking = mobileBounded(part.Thinking, mobileThinkingNote)
		if part.Type == "tool_result" && len(part.Content)+len(part.Structured) > len(mobileToolContent) {
			part.Content, part.Structured = mobileToolContent, nil
		}
		if part.Type == "file" || part.Type == "image" {
			kept = append(kept, *part)
		}
	}
	if wire, err := json.Marshal(row); err == nil && len(wire)+1 <= mobileReplyBytes {
		return row, wire, nil
	}
	note := mobileRowNotice
	row.Parts = append(kept, mobilePart{Type: "text", Text: &note})
	if wire, err := json.Marshal(row); err != nil || len(wire)+1 > mobileReplyBytes {
		return row, nil, errMobileHistoryIncomplete
	} else {
		return row, wire, nil
	}
}

func mobileBounded(value *string, note string) *string {
	if value == nil || len(*value) <= mobilePartBytes {
		return value
	}
	keep := mobilePartBytes
	for keep > 0 && !utf8.RuneStart((*value)[keep]) {
		keep--
	}
	text := (*value)[:keep] + note
	return &text
}
