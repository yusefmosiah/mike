// A second implementation of the hybrid handshake's key derivation, written
// from the specification (../SPEC.md, revision 3) on Go's standard library
// only (crypto/ecdh, crypto/mlkem, crypto/hkdf), plus the standard ML-KEM-768
// vectors against crypto/mlkem. Test-only: nothing here ships.
//
//	pqolmcross hs-check <file>     recompute positive handshake vectors made by any implementation
//	pqolmcross neg-check <file>    run negative handshake vectors and compare their outcomes
//	pqolmcross hs-gen <n>          make n positive vectors from random inputs
//	pqolmcross kem <vectors dir>   run the NIST and Wycheproof vectors a seed-only API can take
package main

import (
	"bytes"
	"crypto/ecdh"
	"crypto/hkdf"
	"crypto/mlkem"
	"crypto/mlkem/mlkemtest"
	"crypto/rand"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strconv"
)

const (
	label         = "x.olm-mlkem768.v3 root and chain"
	kemAlg        = "x.mlkem768"
	publicLen     = 1184
	ciphertextLen = 1088
)

func unhex(s string) ([]byte, error) { return hex.DecodeString(s) }

func lp(b *bytes.Buffer, v []byte) error {
	if len(v) >= 1<<16 {
		return errors.New("field too long for LP")
	}
	_ = binary.Write(b, binary.BigEndian, uint16(len(v)))
	b.Write(v)
	return nil
}

func flag(b *bytes.Buffer, v bool) {
	if v {
		b.WriteByte(1)
	} else {
		b.WriteByte(0)
	}
}

type vector map[string]any

func (v vector) str(k string) (string, error) {
	s, ok := v[k].(string)
	if !ok {
		return "", fmt.Errorf("%s: not a string", k)
	}
	return s, nil
}
func (v vector) hex(k string) ([]byte, error) {
	s, err := v.str(k)
	if err != nil {
		return nil, err
	}
	return unhex(s)
}
func (v vector) boolean(k string) (bool, error) {
	b, ok := v[k].(bool)
	if !ok {
		return false, fmt.Errorf("%s: not a boolean", k)
	}
	return b, nil
}

// view is what one side binds: names, signing keys and the two flags.
type view struct {
	initiatorUser, initiatorDevice, responderUser, responderDevice, kid string
	initiatorEd, responderEd                                            []byte
	lastResort, fallback                                                bool
}

func viewOf(v vector) (view, error) {
	var w view
	var err error
	get := func(dst *string, k string) {
		if err == nil {
			*dst, err = v.str(k)
		}
	}
	get(&w.initiatorUser, "initiator_user_id")
	get(&w.initiatorDevice, "initiator_device_id")
	get(&w.responderUser, "responder_user_id")
	get(&w.responderDevice, "responder_device_id")
	get(&w.kid, "kem_key_id")
	if err != nil {
		return w, err
	}
	if w.initiatorEd, err = v.hex("initiator_ed25519_public"); err != nil {
		return w, err
	}
	if w.responderEd, err = v.hex("responder_ed25519_public"); err != nil {
		return w, err
	}
	if w.lastResort, err = v.boolean("kem_last_resort"); err != nil {
		return w, err
	}
	w.fallback, err = v.boolean("one_time_fallback")
	return w, err
}

// context is the HKDF info of section 7.
func context(w view, ikA, ikB, base, otk, ek, ct []byte) ([]byte, error) {
	var c bytes.Buffer
	for _, f := range []func() error{
		func() error { return lp(&c, []byte(label)) },
		func() error { return lp(&c, []byte(w.initiatorUser)) },
		func() error { return lp(&c, []byte(w.initiatorDevice)) },
		func() error { c.Write(ikA); c.Write(w.initiatorEd); return nil },
		func() error { return lp(&c, []byte(w.responderUser)) },
		func() error { return lp(&c, []byte(w.responderDevice)) },
		func() error { c.Write(ikB); c.Write(w.responderEd); return nil },
		func() error { c.Write(base); c.Write(otk); flag(&c, w.fallback); return nil },
		func() error { return lp(&c, []byte(kemAlg)) },
		func() error { return lp(&c, []byte(w.kid)) },
		func() error {
			flag(&c, w.lastResort)
			ekh, cth := sha256.Sum256(ek), sha256.Sum256(ct)
			c.Write(ekh[:])
			c.Write(cth[:])
			return nil
		},
	} {
		if err := f(); err != nil {
			return nil, err
		}
	}
	return c.Bytes(), nil
}

func schedule(dh1, dh2, dh3, ss, ctx []byte) ([]byte, error) {
	ikm := bytes.Repeat([]byte{0xFF}, 32)
	ikm = append(append(append(append(ikm, dh1...), dh2...), dh3...), ss...)
	return hkdf.Key(sha256.New, ikm, make([]byte, 32), string(ctx), 64)
}

type outcome struct {
	result string // "keys_agree", "keys_differ" or "refused:<reason>"
	out    map[string]any
}

var x = ecdh.X25519()

// x25519 returns nil for the all-zero result (crypto/ecdh refuses it).
func x25519(priv *ecdh.PrivateKey, pub []byte) []byte {
	p, err := x.NewPublicKey(pub)
	if err != nil {
		return nil
	}
	s, err := priv.ECDH(p)
	if err != nil {
		return nil
	}
	return s
}

// exchange runs both sides from raw inputs with an optional mutation, with
// the same semantics as the Rust implementation (README, "Negative vectors").
func exchange(v vector, m map[string]any) (outcome, error) {
	kind := "none"
	if m != nil {
		k, ok := m["kind"].(string)
		if !ok {
			return outcome{}, errors.New("mutation without kind")
		}
		kind = k
	}
	argHex := func(k string) ([]byte, error) {
		s, ok := m[k].(string)
		if !ok {
			return nil, fmt.Errorf("mutation %s: not a string", k)
		}
		return unhex(s)
	}
	keys := map[string]*ecdh.PrivateKey{}
	for _, k := range []string{"initiator_identity_secret", "responder_identity_secret", "base_secret", "one_time_secret"} {
		b, err := v.hex(k)
		if err != nil {
			return outcome{}, err
		}
		if keys[k], err = x.NewPrivateKey(b); err != nil {
			return outcome{}, err
		}
	}
	ika, ikb, base, otk := keys["initiator_identity_secret"], keys["responder_identity_secret"], keys["base_secret"], keys["one_time_secret"]
	seed, err := v.hex("kem_seed")
	if err != nil {
		return outcome{}, err
	}
	kemM, err := v.hex("kem_m")
	if err != nil {
		return outcome{}, err
	}
	dk, err := mlkem.NewDecapsulationKey768(seed)
	if err != nil {
		return outcome{}, err
	}
	ek := dk.EncapsulationKey().Bytes()
	a, err := viewOf(v)
	if err != nil {
		return outcome{}, err
	}
	b := a

	// The initiator.
	ekSeen, otkSeen, ikbSeen := ek, otk.PublicKey().Bytes(), ikb.PublicKey().Bytes()
	switch kind {
	case "none", "responder_view", "ciphertext_flip", "ciphertext_length", "responder_sees_base_key", "responder_sees_initiator_identity":
	case "initiator_sees_kem_public":
		ekSeen, err = argHex("value")
	case "initiator_sees_one_time_key":
		otkSeen, err = argHex("value")
	case "initiator_sees_responder_identity":
		ikbSeen, err = argHex("value")
	default:
		return outcome{}, fmt.Errorf("unknown mutation %q", kind)
	}
	if err != nil {
		return outcome{}, err
	}
	if len(ekSeen) != publicLen {
		return outcome{result: "refused:encapsulation_key_invalid"}, nil
	}
	encKey, err := mlkem.NewEncapsulationKey768(ekSeen)
	if err != nil {
		return outcome{result: "refused:encapsulation_key_invalid"}, nil
	}
	ss, ct, err := mlkemtest.Encapsulate768(encKey, kemM)
	if err != nil {
		return outcome{}, err
	}
	dh1, dh2, dh3 := x25519(ika, otkSeen), x25519(base, ikbSeen), x25519(base, otkSeen)
	if dh1 == nil || dh2 == nil || dh3 == nil {
		return outcome{result: "refused:x25519_all_zero"}, nil
	}
	ctxA, err := context(a, ika.PublicKey().Bytes(), ikbSeen, base.PublicKey().Bytes(), otkSeen, ekSeen, ct)
	if err != nil {
		return outcome{}, err
	}
	okmA, err := schedule(dh1, dh2, dh3, ss, ctxA)
	if err != nil {
		return outcome{}, err
	}

	// The responder.
	ctSeen := append([]byte(nil), ct...)
	baseSeen, ikaSeen := base.PublicKey().Bytes(), ika.PublicKey().Bytes()
	switch kind {
	case "responder_view":
		field, _ := m["field"].(string)
		val := m["value"]
		str := func(dst *string) error {
			s, ok := val.(string)
			if !ok {
				return errors.New("responder_view value: not a string")
			}
			*dst = s
			return nil
		}
		boolean := func(dst *bool) error {
			bv, ok := val.(bool)
			if !ok {
				return errors.New("responder_view value: not a boolean")
			}
			*dst = bv
			return nil
		}
		hexv := func(dst *[]byte) error {
			s, ok := val.(string)
			if !ok {
				return errors.New("responder_view value: not a string")
			}
			h, e := unhex(s)
			*dst = h
			return e
		}
		switch field {
		case "initiator_user_id":
			err = str(&b.initiatorUser)
		case "initiator_device_id":
			err = str(&b.initiatorDevice)
		case "initiator_ed25519_public":
			err = hexv(&b.initiatorEd)
		case "responder_user_id":
			err = str(&b.responderUser)
		case "responder_device_id":
			err = str(&b.responderDevice)
		case "responder_ed25519_public":
			err = hexv(&b.responderEd)
		case "kem_key_id":
			err = str(&b.kid)
		case "kem_last_resort":
			err = boolean(&b.lastResort)
		case "one_time_fallback":
			err = boolean(&b.fallback)
		default:
			err = fmt.Errorf("unknown responder_view field %q", field)
		}
	case "ciphertext_flip":
		i, ok1 := m["byte"].(float64)
		mask, ok2 := m["mask"].(float64)
		if !ok1 || !ok2 || int(i) < 0 || int(i) >= len(ctSeen) {
			return outcome{}, errors.New("ciphertext_flip: bad byte or mask")
		}
		ctSeen[int(i)] ^= byte(mask)
	case "ciphertext_length":
		n, ok := m["length"].(float64)
		if !ok || n < 0 {
			return outcome{}, errors.New("ciphertext_length: bad length")
		}
		resized := make([]byte, int(n))
		copy(resized, ctSeen)
		ctSeen = resized
	case "responder_sees_base_key":
		baseSeen, err = argHex("value")
	case "responder_sees_initiator_identity":
		ikaSeen, err = argHex("value")
	}
	if err != nil {
		return outcome{}, err
	}
	if len(ctSeen) != ciphertextLen {
		return outcome{result: "refused:ciphertext_length"}, nil
	}
	r1, r2, r3 := x25519(otk, ikaSeen), x25519(ikb, baseSeen), x25519(otk, baseSeen)
	if r1 == nil || r2 == nil || r3 == nil {
		return outcome{result: "refused:x25519_all_zero"}, nil
	}
	ssB, err := dk.Decapsulate(ctSeen)
	if err != nil {
		return outcome{}, err
	}
	ctxB, err := context(b, ikaSeen, ikb.PublicKey().Bytes(), baseSeen, otk.PublicKey().Bytes(), ek, ctSeen)
	if err != nil {
		return outcome{}, err
	}
	okmB, err := schedule(r1, r2, r3, ssB, ctxB)
	if err != nil {
		return outcome{}, err
	}
	if !bytes.Equal(okmA, okmB) {
		return outcome{result: "keys_differ"}, nil
	}
	h := hex.EncodeToString
	ekh, cth := sha256.Sum256(ek), sha256.Sum256(ct)
	return outcome{result: "keys_agree", out: map[string]any{
		"initiator_identity_public": h(ika.PublicKey().Bytes()), "responder_identity_public": h(ikb.PublicKey().Bytes()),
		"base_public": h(base.PublicKey().Bytes()), "one_time_public": h(otk.PublicKey().Bytes()),
		"kem_public_sha256": h(ekh[:]), "kem_ciphertext_sha256": h(cth[:]), "kem_shared_secret": h(ss),
		"dh1": h(dh1), "dh2": h(dh2), "dh3": h(dh3), "context": h(ctxA), "root_key": h(okmA[:32]), "chain_key": h(okmA[32:]),
	}}, nil
}

func rnd(n int) string {
	b := make([]byte, n)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

func readJSON(path string, into any) error {
	data, err := os.ReadFile(path)
	if err != nil {
		return err
	}
	return json.Unmarshal(data, into)
}

func hsCheck(path string) error {
	var vs []vector
	if err := readJSON(path, &vs); err != nil {
		return err
	}
	for i, v := range vs {
		want, err := json.Marshal(v["out"])
		if err != nil {
			return err
		}
		delete(v, "out")
		o, err := exchange(v, nil)
		if err != nil {
			return fmt.Errorf("vector %d: %w", i, err)
		}
		if o.result != "keys_agree" {
			return fmt.Errorf("vector %d: %s", i, o.result)
		}
		got, err := json.Marshal(o.out)
		if err != nil {
			return err
		}
		if !bytes.Equal(got, want) {
			return fmt.Errorf("vector %d differs:\n got %s\nwant %s", i, got, want)
		}
	}
	fmt.Printf("go: %d of %d handshake vectors recomputed and equal (%s)\n", len(vs), len(vs), path)
	return nil
}

func negCheck(path string) error {
	var vs []struct {
		Name     string         `json:"name"`
		Input    vector         `json:"input"`
		Mutation map[string]any `json:"mutation"`
		Expect   string         `json:"expect"`
	}
	if err := readJSON(path, &vs); err != nil {
		return err
	}
	for i, v := range vs {
		if v.Mutation == nil || v.Expect == "" || v.Expect == "keys_agree" {
			return fmt.Errorf("negative vector %d (%s) is malformed", i, v.Name)
		}
		o, err := exchange(v.Input, v.Mutation)
		if err != nil {
			return fmt.Errorf("negative vector %d (%s): %w", i, v.Name, err)
		}
		if o.result != v.Expect {
			return fmt.Errorf("negative vector %d (%s): got %s, want %s", i, v.Name, o.result, v.Expect)
		}
	}
	fmt.Printf("go: %d of %d negative vectors had their expected outcome (%s)\n", len(vs), len(vs), path)
	return nil
}

func hsGen(n int) error {
	var vs []vector
	for i := range n {
		v := vector{
			"initiator_user_id": "@go-a" + rnd(3) + ":a.example", "initiator_device_id": rnd(5),
			"responder_user_id": "@go-b" + rnd(3) + ":b.example", "responder_device_id": rnd(5),
			"initiator_identity_secret": rnd(32), "initiator_ed25519_public": rnd(32),
			"responder_identity_secret": rnd(32), "responder_ed25519_public": rnd(32),
			"base_secret": rnd(32), "one_time_secret": rnd(32), "one_time_fallback": (i/2)%2 == 1,
			"kem_seed": rnd(64), "kem_m": rnd(32), "kem_key_id": rnd(4), "kem_last_resort": i%2 == 1,
		}
		o, err := exchange(v, nil)
		if err != nil {
			return err
		}
		if o.result != "keys_agree" {
			return fmt.Errorf("vector %d: %s", i, o.result)
		}
		v["out"] = o.out
		vs = append(vs, v)
	}
	out, err := json.MarshalIndent(vs, "", " ")
	if err != nil {
		return err
	}
	fmt.Println(string(out))
	return nil
}

func main() {
	if len(os.Args) < 3 {
		fmt.Fprintln(os.Stderr, "usage: pqolmcross hs-check <file> | neg-check <file> | hs-gen <n> | kem <vectors dir>")
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "hs-check":
		err = hsCheck(os.Args[2])
	case "neg-check":
		err = negCheck(os.Args[2])
	case "hs-gen":
		var n int
		if n, err = strconv.Atoi(os.Args[2]); err == nil {
			err = hsGen(n)
		}
	case "kem":
		err = kem(os.Args[2])
	default:
		err = fmt.Errorf("unknown command %q", os.Args[1])
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "FAIL:", err)
		os.Exit(1)
	}
}
