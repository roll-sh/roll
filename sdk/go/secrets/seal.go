package secrets

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/ecdh"
	"crypto/hkdf"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"errors"
	"strings"
)

// Sealed is a sealed box, as crates/roll-seal makes it: V 1 is roll-seal-v1, X25519 between a
// fresh key pair and the recipient's 32-byte key; V 2 is roll-seal-v2-p256, ECDH on P-256 with the
// recipient's 65-byte uncompressed point (what a FIPS build of rolld seals with). Both then take
// HKDF-SHA256 with salt epk ‖ recipient and the format's name as info into an AES-256-GCM key, a
// random 12-byte nonce, and a context as the associated data, so a box opens only for the purpose
// it was sealed for.
type Sealed struct {
	V     int    `json:"v"`
	EPK   string `json:"epk"`
	Nonce string `json:"nonce"`
	CT    string `json:"ct"`
}

var b64 = base64.RawURLEncoding

// KeyOptions says how GenerateKey makes a key: P256 for a P-256 key (roll-seal-v2-p256, which a
// FIPS build of rolld needs); X25519 otherwise.
type KeyOptions struct {
	P256 bool
}

// GenerateKey makes the key a sealed resolve is sealed to: X25519, or P-256 with
// KeyOptions{P256: true}. Keep it in the process: its public key (PublicKey) is all the server
// needs.
func GenerateKey(opts ...KeyOptions) (*ecdh.PrivateKey, error) {
	for _, o := range opts {
		if o.P256 {
			return ecdh.P256().GenerateKey(rand.Reader)
		}
	}
	return ecdh.X25519().GenerateKey(rand.Reader)
}

// PublicKey is the base64url form of key's public key, what Resolve's sealing takes: X25519's 32
// bytes, or P-256's 65-byte uncompressed point.
func PublicKey(key *ecdh.PrivateKey) string {
	return b64.EncodeToString(key.PublicKey().Bytes())
}

func boxKey(info string, shared, epk, recipient []byte) ([]byte, error) {
	zero := true
	for _, b := range shared {
		zero = zero && b == 0
	}
	if zero {
		return nil, errors.New("not a usable key")
	}
	salt := append(append(make([]byte, 0, len(epk)+len(recipient)), epk...), recipient...)
	return hkdf.Key(sha256.New, shared, salt, info, 32)
}

// sealContext is the associated data rolld seals a resolve's values with when asked for
// seal_version 2 (crates/roll-secrets/src/api.rs, resolve): the folder in its one spelling, so a
// box for another folder of env doesn't open as this one.
func sealContext(project, env, path, consumer string) string {
	folder := orRoot(path)
	if len(folder) > 1 {
		folder = strings.TrimSuffix(folder, "/")
	}
	return "roll-secrets:v2:" + project + ":" + env + ":" + folder + ":" + strings.TrimSpace(consumer)
}

// Open opens a box sealed to key for context: a V 1 box with an X25519 key, a V 2 box with a P-256
// one.
func Open(box Sealed, key *ecdh.PrivateKey, context string) ([]byte, error) {
	fail := errors.New("the box doesn't open")
	curve, size, info := ecdh.X25519(), 32, "roll-seal-v1"
	switch box.V {
	case 1:
	case 2:
		curve, size, info = ecdh.P256(), 65, "roll-seal-v2-p256"
	default:
		return nil, fail
	}
	if key == nil || key.Curve() != curve {
		return nil, fail
	}
	epk, err1 := b64.DecodeString(box.EPK)
	nonce, err2 := b64.DecodeString(box.Nonce)
	ct, err3 := b64.DecodeString(box.CT)
	if err1 != nil || err2 != nil || err3 != nil || len(epk) != size || len(nonce) != 12 {
		return nil, fail
	}
	pub, err := curve.NewPublicKey(epk)
	if err != nil {
		return nil, fail
	}
	shared, err := key.ECDH(pub)
	if err != nil {
		return nil, fail
	}
	k, err := boxKey(info, shared, epk, key.PublicKey().Bytes())
	if err != nil {
		return nil, fail
	}
	block, _ := aes.NewCipher(k)
	gcm, _ := cipher.NewGCM(block)
	plain, err := gcm.Open(nil, nonce, ct, []byte(context))
	if err != nil {
		return nil, fail
	}
	return plain, nil
}
