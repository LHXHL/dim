package main

import (
	"archive/zip"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"strings"
)

const (
	mobileArtifactCapability = "workspace_artifact_fetch_v1"
	mobileArtifactChunk      = 64 << 10
	mobileArtifactMaxSize    = 25 << 20
	mobileArtifactLimit      = 512
)

var mobileArtifactLink = regexp.MustCompile(`(!?)\[[^\]\n]+\]\(<?(?:\./)?outputs/([A-Za-z0-9_./-]+)>?\)`)

type mobileArtifactWindow struct {
	start, end, sequence uint64
}

type mobileArtifact struct {
	path      string
	mediaType string
	info      os.FileInfo
}

type mobileArtifactImage struct {
	Type      string `json:"type"`
	FileID    string `json:"fileId"`
	MediaType string `json:"mediaType"`
	Size      int64  `json:"size"`
	Version   string `json:"version"`
}

func openMobileArtifact(cwd, relative string) (*os.File, os.FileInfo, error) {
	path := filepath.FromSlash(relative)
	if !filepath.IsLocal(path) || filepath.Clean(path) != path {
		return nil, nil, os.ErrInvalid
	}
	for _, name := range strings.Split(relative, "/") {
		if strings.HasPrefix(name, ".") {
			return nil, nil, os.ErrInvalid
		}
	}
	workspace, err := os.OpenRoot(cwd)
	if err != nil {
		return nil, nil, err
	}
	defer workspace.Close()
	info, err := workspace.Lstat("outputs")
	if err != nil || !info.IsDir() {
		return nil, nil, os.ErrNotExist
	}
	outputs, err := workspace.OpenRoot("outputs")
	if err != nil {
		return nil, nil, err
	}
	defer outputs.Close()
	opened, err := outputs.Stat(".")
	if err != nil || !os.SameFile(info, opened) {
		return nil, nil, os.ErrNotExist
	}
	before, err := outputs.Lstat(path)
	if err != nil || !before.Mode().IsRegular() {
		return nil, nil, os.ErrNotExist
	}
	file, err := openMobileArtifactFile(outputs, path)
	if err != nil {
		return nil, nil, err
	}
	current, err := file.Stat()
	if err != nil || !current.Mode().IsRegular() || !os.SameFile(before, current) {
		file.Close()
		return nil, nil, os.ErrNotExist
	}
	return file, current, nil
}

func mobileArtifactType(file *os.File, info os.FileInfo, relative string) string {
	suffix := strings.ToLower(filepath.Ext(relative))
	var expectedEntry, contentType string
	switch suffix {
	case ".docx":
		expectedEntry, contentType = "word/document.xml", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
	case ".xlsx":
		expectedEntry, contentType = "xl/workbook.xml", "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
	case ".pptx":
		expectedEntry, contentType = "ppt/presentation.xml", "application/vnd.openxmlformats-officedocument.presentationml.presentation"
	default:
		var prefix [512]byte
		n, _ := file.ReadAt(prefix[:], 0)
		detected := http.DetectContentType(prefix[:n])
		switch detected {
		case "image/png":
			if suffix == ".png" {
				return detected
			}
		case "image/jpeg":
			if suffix == ".jpg" || suffix == ".jpeg" {
				return detected
			}
		case "image/webp":
			if suffix == ".webp" {
				return detected
			}
		case "application/pdf":
			if suffix == ".pdf" {
				return detected
			}
		}
		return ""
	}
	reader, err := zip.NewReader(file, info.Size())
	if err != nil {
		return ""
	}
	var types, document bool
	for _, entry := range reader.File {
		types = types || entry.Name == "[Content_Types].xml"
		document = document || entry.Name == expectedEntry
		if types && document {
			return contentType
		}
	}
	return ""
}

func (active *mobileSubscription) registerArtifact(relative string, window mobileArtifactWindow, branch string) (mobilePart, bool) {
	file, info, err := openMobileArtifact(active.cwd, relative)
	if err != nil {
		return mobilePart{}, false
	}
	defer file.Close()
	modified := info.ModTime().UnixMilli()
	if modified < 0 || uint64(modified) < window.start || uint64(modified) > window.end ||
		info.Size() <= 0 || info.Size() > mobileArtifactMaxSize {
		return mobilePart{}, false
	}
	version := fmt.Sprintf("%d-%d", info.ModTime().UnixNano(), info.Size())
	key := sha256.Sum256([]byte(strings.Join([]string{active.SessionID, branch, active.cwd, relative, version}, "\x00")))
	id := fmt.Sprintf("ws_%x", key[:16])
	artifact, exists := active.artifacts[id]
	if !exists {
		if len(active.artifacts) >= mobileArtifactLimit {
			return mobilePart{}, false
		}
		contentType := mobileArtifactType(file, info, relative)
		if contentType == "" {
			return mobilePart{}, false
		}
		artifact = mobileArtifact{relative, contentType, info}
		if active.artifacts == nil {
			active.artifacts = make(map[string]mobileArtifact)
		}
		active.artifacts[id] = artifact
	} else if !os.SameFile(artifact.info, info) {
		return mobilePart{}, false
	}
	if strings.HasPrefix(artifact.mediaType, "image/") {
		return mobilePart{Type: "image", Source: &mobileArtifactImage{"file", id, artifact.mediaType, info.Size(), version}}, true
	}
	return mobilePart{
		Type: "file", FileID: id, Name: filepath.Base(relative), MediaType: artifact.mediaType, Size: info.Size(), Version: version,
	}, true
}

func (active *mobileSubscription) projectArtifacts(ctx context.Context, messages []mobileMessage) {
	for i := range messages {
		row := &messages[i]
		if row.artifactWindow == nil || row.artifactsProjected || ctx.Err() != nil {
			continue
		}
		row.artifactsProjected = true
		var parts []mobilePart
		seen := make(map[string]bool)
		for j, part := range row.Parts {
			if part.Type != "text" || part.Text == nil {
				continue
			}
			lines := strings.Split(*part.Text, "\n")
			var fence byte
			for k, line := range lines {
				trimmed := strings.TrimSpace(line)
				if strings.HasPrefix(trimmed, "```") || strings.HasPrefix(trimmed, "~~~") {
					if fence == 0 {
						fence = trimmed[0]
					} else if fence == trimmed[0] && strings.Trim(trimmed, string(fence)) == "" {
						fence = 0
					}
					continue
				}
				if fence != 0 || len(seen) >= 16 {
					continue
				}
				match := mobileArtifactLink.FindStringSubmatchIndex(line)
				if match == nil || strings.Count(line[:match[0]], "`")%2 != 0 {
					continue
				}
				relative := line[match[4]:match[5]]
				artifact, registered := active.registerArtifact(relative, *row.artifactWindow, row.branch)
				if !registered {
					continue
				}
				if !seen[relative] {
					parts = append(parts, artifact)
					seen[relative] = true
				}
				if artifact.Source != nil && match[3] > match[2] {
					lines[k] = line[:match[0]] + line[match[1]:]
				}
			}
			text := strings.Join(lines, "\n")
			row.Parts[j].Text = &text
		}
		row.Parts = append(row.Parts, parts...)
	}
}

type mobileArtifactChunkReply struct {
	FileID    string `json:"fileId"`
	Total     int64  `json:"total"`
	MediaType string `json:"mediaType"`
	Base64    string `json:"base64"`
	EOF       bool   `json:"eof"`
}

func (b *mobileBusiness) fetchArtifact(ctx context.Context, raw json.RawMessage) (any, *mobileError) {
	var req struct {
		SessionID string `json:"sessionId"`
		FileID    string `json:"fileId"`
		Offset    int64  `json:"offset"`
		Length    int64  `json:"length"`
	}
	if readMobileParams(raw, &req) != nil || req.SessionID == "" || req.FileID == "" ||
		req.Offset < 0 || req.Length < 1 || req.Length > mobileArtifactChunk {
		return nil, &mobileError{Code: -32602, Message: "Invalid file.fetch request"}
	}
	if b.active == nil || req.SessionID != b.active.SessionID || b.historyAuthorize(ctx) != nil {
		return nil, &mobileError{Code: -32602, Message: "Unknown fileId"}
	}
	artifact, ok := b.active.artifacts[req.FileID]
	if !ok {
		return nil, &mobileError{Code: -32602, Message: "Unknown fileId"}
	}
	file, current, err := openMobileArtifact(b.active.cwd, artifact.path)
	if err != nil {
		return nil, &mobileError{Code: -32011, Message: "File is gone"}
	}
	defer file.Close()
	total := artifact.info.Size()
	same := func(info os.FileInfo) bool {
		return os.SameFile(artifact.info, info) && info.Size() == total && info.ModTime().Equal(artifact.info.ModTime())
	}
	if !same(current) {
		return nil, &mobileError{Code: -32013, Message: "File changed"}
	}
	if req.Offset >= total {
		return nil, &mobileError{Code: -32602, Message: "Invalid file offset"}
	}
	length := min(req.Length, total-req.Offset)
	data := make([]byte, length)
	n, err := file.ReadAt(data, req.Offset)
	if n != len(data) || err != nil && !errors.Is(err, io.EOF) {
		return nil, &mobileError{Code: -32000, Message: "file.fetch failed"}
	}
	final, err := file.Stat()
	if err != nil || !same(final) {
		return nil, &mobileError{Code: -32013, Message: "File changed"}
	}
	if b.historyAuthorize(ctx) != nil {
		return nil, &mobileError{Code: -32602, Message: "Unknown fileId"}
	}
	return mobileArtifactChunkReply{req.FileID, total, artifact.mediaType, base64.StdEncoding.EncodeToString(data), req.Offset+length == total}, nil
}
