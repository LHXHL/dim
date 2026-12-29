package main

import (
	"bytes"
	"crypto/ed25519"
	"crypto/hkdf"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/hex"
	"encoding/pem"
	"errors"
	"slices"
	"time"

	"github.com/arcships/rutis-network/link/tcp"
)

type lanCertificate struct {
	Issuer []byte `json:"issuer"`
	Leaf   []byte `json:"leaf"`
	Seed   []byte `json:"seed"`
}

type lanIssuer struct {
	cert *x509.Certificate
	key  ed25519.PrivateKey
}

func (id identity) issuerKey() (ed25519.PrivateKey, error) {
	seed, err := hkdf.Key(sha256.New, id.Seed, id.Secret, "Dim LAN client certificate issuer v1", ed25519.SeedSize)
	if err != nil {
		return nil, err
	}
	return ed25519.NewKeyFromSeed(seed), nil
}

func (id identity) lanIssuer() (lanIssuer, error) {
	key, err := id.issuerKey()
	if err != nil {
		return lanIssuer{}, err
	}
	pub := key.Public().(ed25519.PublicKey)
	now := time.Now()
	template := &x509.Certificate{
		Subject:   pkix.Name{CommonName: "Dim LAN " + hex.EncodeToString(fingerprint(pub))},
		NotBefore: now.Add(-time.Hour), NotAfter: now.AddDate(10, 0, 0),
		BasicConstraintsValid: true, IsCA: true, MaxPathLenZero: true,
		KeyUsage: x509.KeyUsageCertSign,
	}
	der, err := x509.CreateCertificate(rand.Reader, template, template, pub, key)
	if err != nil {
		return lanIssuer{}, err
	}
	cert, err := x509.ParseCertificate(der)
	return lanIssuer{cert, key}, err
}

func lanServerName(pin []byte) string { return hex.EncodeToString(pin) + ".dim.invalid" }

func (ca lanIssuer) issue(pub ed25519.PublicKey) ([]byte, error) {
	return ca.issueForPeer(pub, "")
}

func (ca lanIssuer) issueForPeer(pub ed25519.PublicKey, peerID string) ([]byte, error) {
	now := time.Now()
	leaf := &x509.Certificate{
		Subject:               pkix.Name{CommonName: peerID},
		NotBefore:             now.Add(-time.Minute),
		NotAfter:              now.AddDate(1, 0, 0),
		BasicConstraintsValid: true,
		KeyUsage:              x509.KeyUsageDigitalSignature,
		ExtKeyUsage:           []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth},
	}
	return x509.CreateCertificate(rand.Reader, leaf, ca.cert, pub, ca.key)
}

const boundEnrollment = "enroll-bound-v1"

type enrollmentRequest struct {
	Operation       string `json:"operation"`
	QueryEnrollment bool   `json:"queryEnrollment,omitempty"`
	Proof           []byte `json:"proof,omitempty"`
	Secret          []byte `json:"secret,omitempty"`
	CSR             []byte `json:"csr,omitempty"`
}
type enrollmentReply struct {
	BoundEnrollment bool   `json:"boundEnrollment,omitempty"`
	ServerCert      []byte `json:"serverCert,omitempty"`
	Port            int    `json:"port,omitempty"`
	Issuer          []byte `json:"issuer,omitempty"`
	Certificate     []byte `json:"certificate,omitempty"`
	Error           string `json:"error,omitempty"`
}

func enrollmentProof(secret, csr []byte, binding *tcp.ChannelBinding) []byte {
	if binding == nil || binding.Type != "tls-exporter" || len(binding.Data) != 32 {
		return nil
	}
	mac := hmac.New(sha256.New, secret)
	mac.Write([]byte("Dim LAN enrollment v1\x00"))
	mac.Write(binding.Data)
	mac.Write(csr)
	return mac.Sum(nil)
}

func (id identity) issueForCSR(csrDER, issuer []byte, peerID string) (enrollmentReply, error) {
	csr, err := x509.ParseCertificateRequest(csrDER)
	if err != nil || csr.CheckSignature() != nil {
		return enrollmentReply{Error: "admission-malformed"}, nil
	}
	key, ok := csr.PublicKey.(ed25519.PublicKey)
	if !ok {
		return enrollmentReply{Error: "admission-malformed"}, nil
	}
	caCert, err := x509.ParseCertificate(issuer)
	if err != nil {
		return enrollmentReply{}, err
	}
	signer, err := id.issuerKey()
	if err != nil {
		return enrollmentReply{}, err
	}
	ca := lanIssuer{cert: caCert, key: signer}
	leaf, err := ca.issueForPeer(key, peerID)
	return enrollmentReply{Issuer: ca.cert.Raw, Certificate: leaf}, err
}

func (id identity) enroll(request enrollmentRequest, issuer []byte, binding *tcp.ChannelBinding) (enrollmentReply, error) {
	switch request.Operation {
	case boundEnrollment:
		proof := enrollmentProof(id.Secret, request.CSR, binding)
		if proof == nil {
			return enrollmentReply{Error: "channel-binding-unavailable"}, nil
		}
		if len(request.Secret) != 0 || !hmac.Equal(proof, request.Proof) {
			return enrollmentReply{Error: "admission-denied"}, nil
		}
	case "enroll":
		if len(request.Proof) != 0 || !hmac.Equal(id.Secret, request.Secret) {
			return enrollmentReply{Error: "admission-denied"}, nil
		}
	default:
		return enrollmentReply{Error: "admission-denied"}, nil
	}
	return id.issueForCSR(request.CSR, issuer, "")
}

func (c lanCertificate) validate() error {
	if len(c.Seed) != ed25519.SeedSize {
		return errors.New("invalid client key")
	}
	ca, err := x509.ParseCertificate(c.Issuer)
	if err != nil {
		return err
	}
	leaf, err := x509.ParseCertificate(c.Leaf)
	if err != nil {
		return err
	}
	pub, ok := leaf.PublicKey.(ed25519.PublicKey)
	if !ok || leaf.IsCA || !bytes.Equal(pub, ed25519.NewKeyFromSeed(c.Seed).Public().(ed25519.PublicKey)) || !ca.IsCA || !slices.Contains(leaf.ExtKeyUsage, x509.ExtKeyUsageClientAuth) {
		return errors.New("invalid issued client certificate")
	}
	roots := x509.NewCertPool()
	roots.AddCert(ca)
	_, err = leaf.Verify(x509.VerifyOptions{Roots: roots, KeyUsages: []x509.ExtKeyUsage{x509.ExtKeyUsageClientAuth}})
	return err
}

func privateKeyPEM(key ed25519.PrivateKey) ([]byte, error) {
	der, err := x509.MarshalPKCS8PrivateKey(key)
	if err != nil {
		return nil, err
	}
	return pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: der}), nil
}

func certificatePEM(der []byte) []byte {
	return pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
}
