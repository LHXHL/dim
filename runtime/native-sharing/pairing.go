package main

import (
	"bytes"
	"crypto/aes"
	"crypto/cipher"
	"crypto/hkdf"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base32"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"strings"
	"time"

	"github.com/bytemare/cpace"
	"github.com/bytemare/ecc"
	"github.com/bytemare/hash"
)

const codeAlphabet = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"

var portEncoding = base32.NewEncoding(codeAlphabet).WithPadding(base32.NoPadding)

var errPairingCode = errors.New("Pairing code is invalid or expired. Generate a new code on the other computer.")

type pairingCode struct {
	Code      string    `json:"code"`
	ExpiresAt time.Time `json:"expiresAt"`
	Failures  int       `json:"failures,omitempty"`
}

func issuePairingCode(dir string) (*pairingCode, error) {
	s, err := editSettings(dir, func(s *settings) error {
		if !s.Enabled {
			return errors.New("enable sharing before creating a pairing code")
		}
		var digits [12]byte
		if _, err := rand.Read(digits[:]); err != nil {
			return err
		}
		for i, v := range digits {
			digits[i] = codeAlphabet[v&31]
		}
		s.Grant = &pairingCode{Code: string(digits[:4]) + "-" + string(digits[4:8]) + "-" + string(digits[8:]), ExpiresAt: time.Now().UTC().Add(5 * time.Minute)}
		return nil
	})
	if err != nil {
		return nil, err
	}
	st, err := localStatus(dir, s, false)
	if err != nil {
		return nil, err
	}
	issued := *s.Grant
	for _, link := range st.Types {
		if link.ID != "lan" || link.State != "ready" {
			continue
		}
		var ports lanPorts
		if err := json.Unmarshal(link.Config, &ports); err != nil {
			return nil, err
		}
		if ports.Port > 0 && ports.Port != defaultLANPort {
			issued.Code += "-" + portEncoding.EncodeToString(binary.BigEndian.AppendUint16(nil, uint16(ports.Port)))
		}
	}
	return &issued, nil
}

func parsePairingCode(value string) (string, uint16, error) {
	if strings.HasPrefix(strings.ToUpper(strings.TrimSpace(value)), "DIM1-") {
		return "", 0, errCredential
	}
	compact := strings.NewReplacer("-", "", " ", "", "O", "0", "I", "1", "L", "1").Replace(strings.ToUpper(strings.TrimSpace(value)))
	var port uint16
	if len(compact) == 16 {
		suffix := compact[12:]
		raw, err := portEncoding.DecodeString(suffix)
		if err != nil || len(raw) != 2 || portEncoding.EncodeToString(raw) != suffix {
			return "", 0, errPairingCode
		}
		port = binary.BigEndian.Uint16(raw)
		if port == 0 {
			return "", 0, errPairingCode
		}
		compact = compact[:12]
	}
	if len(compact) != 12 || strings.Trim(compact, codeAlphabet) != "" {
		return "", 0, errPairingCode
	}
	return compact[:4] + "-" + compact[4:8] + "-" + compact[8:], port, nil
}

type pairOffer struct {
	Pin     []byte `json:"pin,omitempty"`
	Session []byte `json:"session,omitempty"`
	Share   []byte `json:"share,omitempty"`
	Error   string `json:"error,omitempty"`
}
type pairProof struct {
	Share      []byte `json:"share"`
	Proof      []byte `json:"proof"`
	DeviceName string `json:"deviceName,omitempty"`
}
type pairReply struct {
	Sealed []byte `json:"sealed,omitempty"`
	Error  string `json:"error,omitempty"`
}
type pairOfferState struct {
	protocol              *cpace.CPace
	grant                 pairingCode
	dir, generation, link string
}

func pairingParams(pin []byte) *cpace.Parameters {
	p := cpace.Parameters{Group: ecc.Ristretto255Sha512, Hash: hash.SHA512}
	return p.Init([]byte("dim/pair/server/v1"), []byte("dim/pair/client/v1"), pin)
}

func offerPairing(dir, generation, link string) (pairOffer, *pairOfferState, error) {
	s, err := readSettings(dir)
	if err != nil {
		return pairOffer{}, nil, err
	}
	if reason := s.admissionError(generation, link); reason != "" {
		return pairOffer{Error: reason}, nil, nil
	}
	if s.Grant == nil || !time.Now().Before(s.Grant.ExpiresAt) {
		return pairOffer{Error: "pairing-code-invalid"}, nil, nil
	}
	pin := s.Identity.credential().Pin
	protocol := pairingParams(pin).Initiator()
	share, sid, err := protocol.Start([]byte(s.Grant.Code), nil)
	if err != nil {
		return pairOffer{}, nil, err
	}
	return pairOffer{Pin: pin, Session: sid, Share: share.Encode()}, &pairOfferState{protocol, *s.Grant, dir, generation, link}, nil
}

func pairingKeys(protocol *cpace.CPace, share []byte) ([]byte, cipher.AEAD, error) {
	peer := ecc.Ristretto255Sha512.NewElement()
	if err := peer.Decode(share); err != nil {
		return nil, nil, errPairingCode
	}
	secret, err := protocol.Finish(peer)
	if err != nil {
		return nil, nil, errPairingCode
	}
	proof := hmac.New(sha256.New, secret)
	io.WriteString(proof, "dim/pair/v1/client-confirmation")
	key, err := hkdf.Key(sha256.New, secret, nil, "dim/pair/v1/credential", 32)
	if err != nil {
		return nil, nil, err
	}
	block, err := aes.NewCipher(key)
	if err != nil {
		return nil, nil, err
	}
	seal, err := cipher.NewGCMWithRandomNonce(block)
	return proof.Sum(nil), seal, err
}

func (pending *pairOfferState) redeem(request pairProof) (pairReply, error) {
	proof, seal, err := pairingKeys(pending.protocol, request.Share)
	if err != nil {
		return pairReply{Error: "pairing-code-invalid"}, nil
	}
	confirmed := hmac.Equal(proof, request.Proof)
	var peerSecret []byte
	var peerID string
	if confirmed {
		peerSecret, err = randomBytes(secretSize)
		if err != nil {
			return pairReply{}, err
		}
		peerID, err = newPeerID()
		if err != nil {
			return pairReply{}, err
		}
	}
	s, err := editSettings(pending.dir, func(s *settings) error {
		if reason := s.admissionError(pending.generation, pending.link); reason != "" {
			return admissionRefusal(reason)
		}
		if s.Grant == nil || s.Grant.Code != pending.grant.Code || !s.Grant.ExpiresAt.Equal(pending.grant.ExpiresAt) || !time.Now().Before(s.Grant.ExpiresAt) {
			return errPairingCode
		}
		if !confirmed {
			s.Grant.Failures++
			if s.Grant.Failures < 8 {
				return nil
			}
		} else {
			s.Peers = append(s.Peers, pairedPeer{
				ID:        peerID,
				Name:      sanitizePairedPeerName(request.DeviceName),
				Transport: pending.link,
				Secret:    peerSecret,
				PairedAt:  time.Now().UTC(),
			})
		}
		s.Grant = nil
		return nil
	})
	if errors.Is(err, errPairingCode) || (err == nil && !confirmed) {
		return pairReply{Error: "pairing-code-invalid"}, nil
	}
	var refusal admissionRefusal
	if errors.As(err, &refusal) {
		return pairReply{Error: string(refusal)}, nil
	}
	if err != nil {
		return pairReply{}, err
	}
	c := s.Identity.credential()
	return pairReply{Sealed: seal.Seal(nil, nil, peerSecret, c.Pin)}, nil
}

type pairInput struct {
	Code       string `json:"code"`
	Expected   []byte `json:"expected,omitempty"`
	DeviceName string `json:"deviceName,omitempty"`
}

func (input pairInput) answer(offer pairOffer) (pairProof, cipher.AEAD, error) {
	if offer.Error != "" {
		return pairProof{}, nil, pairRefusal(offer.Error)
	}
	if len(offer.Pin) != pinSize || len(offer.Session) != 16 {
		return pairProof{}, nil, errors.New("malformed pairing offer")
	}
	if len(input.Expected) > 0 && !bytes.Equal(input.Expected, offer.Pin) {
		return pairProof{}, nil, errPinMismatch
	}
	protocol := pairingParams(offer.Pin).Responder()
	share, _, err := protocol.Start([]byte(input.Code), offer.Session)
	if err != nil {
		return pairProof{}, nil, err
	}
	proof, seal, err := pairingKeys(protocol, offer.Share)
	return pairProof{Share: share.Encode(), Proof: proof, DeviceName: sanitizeOptionalDeviceName(input.DeviceName)}, seal, err
}

func openPairReply(reply pairReply, seal cipher.AEAD, pin []byte) (credential, error) {
	if reply.Error != "" {
		return credential{}, pairRefusal(reply.Error)
	}
	secret, err := seal.Open(nil, nil, reply.Sealed, pin)
	if err != nil || len(secret) != secretSize {
		return credential{}, errPairingCode
	}
	return credential{pin, secret}, nil
}

func pairingErrorCode(err error) string {
	var refusal admissionRefusal
	switch {
	case errors.As(err, &refusal):
		return string(refusal)
	case errors.Is(err, errPinMismatch):
		return "pin-mismatch"
	case errors.Is(err, errPairingCode):
		return "pairing-code-invalid"
	default:
		return "admission-malformed"
	}
}

func pairRefusal(value string) error {
	switch value {
	case "pairing-code-invalid", "sharing-disabled", "revoked":
		return admissionRefusal(value)
	default:
		return errors.New("malformed pairing response")
	}
}
