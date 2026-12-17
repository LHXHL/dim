package main

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"slices"
	"strings"
)

const mobileNativeUploadMethod = "native.uploadSessionFile"

type mobileNativeUploadHeader struct {
	SessionID  string `json:"sessionId"`
	Name       string `json:"name"`
	ByteLength int64  `json:"byteLength"`
	Image      bool   `json:"image"`
}

type mobileNativeImage struct {
	Type      string `json:"type"`
	FileID    string `json:"fileId"`
	MediaType string `json:"mediaType"`
}

type mobileNativeFile struct {
	Path  string             `json:"path"`
	Image *mobileNativeImage `json:"image,omitempty"`
}

type mobileFileImport func(context.Context, mobileNativeUploadHeader, io.Reader, func(context.Context) error) (receipt mobileNativeFile, mayHaveImported bool, err error)

func (h mobileNativeUploadHeader) rejectedBeforeImport(raw json.RawMessage) bool {
	var failure mobileBackendError
	if json.Unmarshal(raw, &failure) != nil {
		return false
	}
	switch failure.Data.Kind {
	case "attachment_invalid", "attachment_too_large":
		return failure.Code == -32000
	case "invalid_params":
		return h.Image && failure.Code == -32602 && strings.HasPrefix(failure.Message, "Invalid image: ")
	default:
		return false
	}
}

func (b *mobileBackend) importFile(dial func(context.Context) (io.ReadWriteCloser, error)) mobileFileImport {
	return func(ctx context.Context, header mobileNativeUploadHeader, body io.Reader, authorize func(context.Context) error) (mobileNativeFile, bool, error) {
		var receipt mobileNativeFile
		open := dialMobileBackend
		if b.legacy {
			open = openMobileBackend
		}
		channel, err := open(ctx, dial, b.authorization)
		if err != nil {
			return receipt, false, err
		}
		defer channel.conn.Close()
		if channel.instanceID != b.instanceID || channel.legacy != b.legacy ||
			(b.authorization != nil && (!b.iosInput || !channel.iosInput || !slices.Contains(b.features, mobileNativeUploadMethod))) ||
			!slices.Contains(channel.features, mobileNativeUploadMethod) {
			return receipt, false, errors.New("the attachment target changed before upload")
		}
		stop := context.AfterFunc(ctx, func() { _ = channel.conn.Close() })
		defer stop()
		if err := json.NewEncoder(channel.conn).Encode(mobileBackendRequest{"2.0", 2, mobileNativeUploadMethod, header}); err != nil {
			return receipt, false, err
		}
		frames, _ := channel.readFrames(ctx)
		select {
		case <-ctx.Done():
			return receipt, false, ctx.Err()
		case frame, ok := <-frames:
			if !ok || frame.ID != nil || frame.Method != mobileNativeUploadMethod+".ready" {
				return receipt, false, errors.New("the native App Server did not admit the attachment")
			}
		}
		if err := authorize(ctx); err != nil {
			return receipt, false, err
		}
		writing := make(chan error, 1)
		go func() {
			_, err := io.CopyN(channel.conn, body, header.ByteLength)
			writing <- err
		}()
		defer func() {
			_ = channel.conn.Close()
			if writing != nil {
				<-writing
			}
		}()
		for {
			select {
			case <-ctx.Done():
				return receipt, true, ctx.Err()
			case err := <-writing:
				writing = nil
				if err != nil {
					return receipt, true, err
				}
			case frame, ok := <-frames:
				if !ok || frame.ID == nil || *frame.ID != 2 || frame.Method != "" {
					return receipt, true, errMobileAttachmentPending
				}
				if len(frame.Error) != 0 {
					if len(frame.Result) == 0 && header.rejectedBeforeImport(frame.Error) {
						return receipt, false, errMobileAttachmentRejected
					}
					return receipt, true, errMobileAttachmentPending
				}
				if json.Unmarshal(frame.Result, &receipt) != nil || receipt.Path == "" ||
					(header.Image && (receipt.Image == nil || receipt.Image.Type != "file" ||
						receipt.Image.FileID == "" || receipt.Image.MediaType == "")) ||
					(!header.Image && receipt.Image != nil) {
					return mobileNativeFile{}, true, errMobileAttachmentPending
				}
				return receipt, true, nil
			}
		}
	}
}
