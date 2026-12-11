package main

import (
	"bytes"
	"crypto/mlkem"
	"crypto/mlkem/mlkemtest"
	"encoding/json"
	"fmt"
	"strconv"
)

type group map[string]any

func groups(path, set string) ([]group, error) {
	var f struct {
		TestGroups []group `json:"testGroups"`
	}
	if err := readJSON(path, &f); err != nil {
		return nil, err
	}
	var out []group
	for _, g := range f.TestGroups {
		if set == "" || g["parameterSet"] == set {
			out = append(out, g)
		}
	}
	return out, nil
}

func tests(g group) []map[string]any {
	var out []map[string]any
	ts, _ := g["tests"].([]any)
	for _, t := range ts {
		if m, ok := t.(map[string]any); ok {
			out = append(out, m)
		}
	}
	return out
}

func field(t map[string]any, k string) []byte {
	s, _ := t[k].(string)
	b, err := unhex(s)
	if err != nil {
		return nil
	}
	return b
}

// kem runs the standard's ML-KEM-768 vectors that a seed-only API can take
// against crypto/mlkem. The expanded-decapsulation-key vectors are counted as
// not run: Go accepts only the 64-byte seed, as the handshake stores.
func kem(dir string) error {
	n := map[string]int{}
	fail := func(what string, t map[string]any) error { return fmt.Errorf("%s tcId %v FAILED", what, t["tcId"]) }

	gs, err := groups(dir+"/nist/key-gen.json", "ML-KEM-768")
	if err != nil {
		return err
	}
	for _, g := range gs {
		for _, t := range tests(g) {
			dk, err := mlkem.NewDecapsulationKey768(append(field(t, "d"), field(t, "z")...))
			if err != nil || !bytes.Equal(dk.EncapsulationKey().Bytes(), field(t, "ek")) {
				return fail("nist keygen", t)
			}
			n["nist keygen (seed to encapsulation key)"]++
		}
	}
	if gs, err = groups(dir+"/nist/encap-decap.json", "ML-KEM-768"); err != nil {
		return err
	}
	for _, g := range gs {
		for _, t := range tests(g) {
			switch g["function"] {
			case "encapsulation":
				ek, err := mlkem.NewEncapsulationKey768(field(t, "ek"))
				if err != nil {
					return fail("nist encapsulation", t)
				}
				k, c, err := mlkemtest.Encapsulate768(ek, field(t, "m"))
				if err != nil || !bytes.Equal(c, field(t, "c")) || !bytes.Equal(k, field(t, "k")) {
					return fail("nist encapsulation", t)
				}
				n["nist encapsulation"]++
			case "encapsulationKeyCheck":
				_, err := mlkem.NewEncapsulationKey768(field(t, "ek"))
				if (err == nil) != (t["testPassed"] == true) {
					return fail("nist encapsulation key check", t)
				}
				n["nist encapsulation key check"]++
			default:
				n["nist not run (needs an expanded decapsulation key, which Go does not accept)"]++
			}
		}
	}
	if gs, err = groups(dir+"/wycheproof/mlkem_768_test.json", "ML-KEM-768"); err != nil {
		return err
	}
	for _, g := range gs {
		for _, t := range tests(g) {
			valid := t["result"] == "valid"
			dk, err := mlkem.NewDecapsulationKey768(field(t, "seed"))
			var k []byte
			if err == nil {
				k, err = dk.Decapsulate(field(t, "c"))
			}
			if valid != (err == nil) || (valid && (!bytes.Equal(k, field(t, "K")) || !bytes.Equal(dk.EncapsulationKey().Bytes(), field(t, "ek")))) {
				return fail("wycheproof decaps", t)
			}
			n["wycheproof seed and ciphertext to K, valid="+strconv.FormatBool(valid)]++
		}
	}
	if gs, err = groups(dir+"/wycheproof/mlkem_768_keygen_seed_test.json", "ML-KEM-768"); err != nil {
		return err
	}
	for _, g := range gs {
		for _, t := range tests(g) {
			dk, err := mlkem.NewDecapsulationKey768(field(t, "seed"))
			if err != nil || !bytes.Equal(dk.EncapsulationKey().Bytes(), field(t, "ek")) {
				return fail("wycheproof keygen", t)
			}
			n["wycheproof keygen (seed to encapsulation key)"]++
		}
	}
	if gs, err = groups(dir+"/wycheproof/mlkem_768_encaps_test.json", "ML-KEM-768"); err != nil {
		return err
	}
	for _, g := range gs {
		for _, t := range tests(g) {
			valid := t["result"] == "valid"
			ek, err := mlkem.NewEncapsulationKey768(field(t, "ek"))
			var k, c []byte
			if err == nil {
				k, c, err = mlkemtest.Encapsulate768(ek, field(t, "m"))
			}
			if valid != (err == nil) || (valid && (!bytes.Equal(c, field(t, "c")) || !bytes.Equal(k, field(t, "K")))) {
				return fail("wycheproof encaps", t)
			}
			n["wycheproof encapsulation, valid="+strconv.FormatBool(valid)]++
		}
	}
	if gs, err = groups(dir+"/wycheproof/mlkem_768_semi_expanded_decaps_test.json", ""); err != nil {
		return err
	}
	for _, g := range gs {
		n["wycheproof not run (expanded decapsulation keys)"] += len(tests(g))
	}
	out, err := json.MarshalIndent(n, "", "  ")
	if err != nil {
		return err
	}
	fmt.Println("go crypto/mlkem:", string(out))
	if n["nist keygen (seed to encapsulation key)"] != 25 || n["nist encapsulation"] != 25 || n["nist encapsulation key check"] != 10 ||
		n["wycheproof keygen (seed to encapsulation key)"] != 100 ||
		n["wycheproof seed and ciphertext to K, valid=true"]+n["wycheproof seed and ciphertext to K, valid=false"] != 201 ||
		n["wycheproof encapsulation, valid=true"]+n["wycheproof encapsulation, valid=false"] != 265 {
		return fmt.Errorf("unexpected vector counts (a file changed?)")
	}
	return nil
}
