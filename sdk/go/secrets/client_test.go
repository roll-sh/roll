package secrets

import (
	"bytes"
	"context"
	"crypto/ecdh"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync"
	"testing"
	"time"
)

// A box sealed by rolld's seal_to with a fixed key, as a seal_version 2 resolve of prj_a's
// production root for app:web is.
const (
	vectorKey     = "AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA"
	vectorContext = "roll-secrets:v2:prj_a:production:/:app:web"
)

var vectorBox = Sealed{V: 1, EPK: "4VGo4G8Cos9YLaeRaeO2xuzOOYy2BYe7w9MvFEJjp3Y", Nonce: "ULZjxqgWrPvCD7rT", CT: "eiOEoWgfJ3dsUzohRzqbLtxVLfxr63k6nxqE-c28sVf68sWmj_IIV0rLvi8YHEM"}

func vectorPrivateKey(t *testing.T) *ecdh.PrivateKey {
	raw, err := b64.DecodeString(vectorKey)
	if err != nil {
		t.Fatal(err)
	}
	k, err := ecdh.X25519().NewPrivateKey(raw)
	if err != nil {
		t.Fatal(err)
	}
	return k
}

// @roll/secrets' own vector (packages/secrets/test/seal.test.ts): sealed by rolld
// (crates/roll-secrets/src/crypto.rs seal_to, through POST …/resolve with seal_to) to the same key.
var fromRust = Sealed{V: 1, EPK: "9PO9fuY7QZoMBtaL5PMjpi6H10M9S1AwI39B8G0vFwU", Nonce: "ksbfrm7uIhUUg1Fd", CT: "ynCWA9hcEEbY57aJSraE_2EF7dVVVHEZcQKs45UeXnOWMVc3Fg6lLgCp2YO8kBSphzOUGSYDPA1XdwZl6A7UrOU"}

// Its seal_version 2 vector: the same values, sealed for the folder /api.
var fromRustV2 = Sealed{V: 1, EPK: "tlPdavb3YZY1q4NDLlEHzoaXY9yfJfyqjs_-8xU0Zlc", Nonce: "pFQ_N3bty1ao5Qsw", CT: "Jyma6EjgodjfWNIok_lLow6nn_Bi4GMlvkaulkA91qcagBdp_6M_yIqi_we2qtxN7Q4Psl1UY2lCe07qr8M5VXw"}

// No answer is an *Error (status 0, io) naming neither the URL's token nor a value; a read is
// tried again on a 5xx, a write and a 4xx never.
func TestNoAnswerIsAnErrorAndAReadIsTriedAgain(t *testing.T) {
	// Nothing listens on port 1: the connection is refused at once.
	c := &Client{API: "http://127.0.0.1:1", Token: "rlt_fake_token", Project: "prj_a", Retries: -1}
	_, err := c.Values(context.Background(), "staging", "")
	var e *Error
	if !errors.As(err, &e) || e.Status != 0 || e.Code != "io" || e.Err == nil || strings.Contains(e.Error(), "rlt_fake_token") {
		t.Fatalf("no answer: %#v", err)
	}
	if _, err := (&Client{API: "http://api.roll.example", Token: "rlt_fake", Project: "prj_a"}).Values(context.Background(), "staging", ""); !errors.As(err, &e) || e.Code != "config" {
		t.Fatalf("plain http:// elsewhere is refused: %v", err)
	}
	var mu sync.Mutex
	seen := map[string]int{}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		seen[r.Method]++
		n := seen[r.Method]
		mu.Unlock()
		switch {
		case r.Method != http.MethodGet:
			w.WriteHeader(http.StatusServiceUnavailable)
		case strings.HasSuffix(r.URL.Path, "/totp"):
			w.WriteHeader(http.StatusNotFound)
		case n < 3:
			w.WriteHeader(http.StatusBadGateway)
		default:
			_, _ = w.Write([]byte(`{"values":{"FAKE":"fake-value"},"problems":[],"leases":[]}`))
		}
	}))
	defer srv.Close()
	count := func(m string) int {
		mu.Lock()
		defer mu.Unlock()
		return seen[m]
	}
	c = &Client{API: srv.URL, Token: "rlt_fake", Project: "prj_a"}
	v, err := c.Values(context.Background(), "staging", "")
	if err != nil || v.Values["FAKE"] != "fake-value" || count(http.MethodGet) != 3 {
		t.Fatalf("two 502s, then the answer: %v %v %d", v, err, count(http.MethodGet))
	}
	if _, err := c.Set(context.Background(), "staging", "", "FAKE", "fake-value-2", SetOptions{}); err == nil || count(http.MethodPut) != 1 {
		t.Fatalf("a write is tried once: %v %d", err, count(http.MethodPut))
	}
	before := count(http.MethodGet)
	if _, err := c.TOTP(context.Background(), "staging", "", "FAKE"); err == nil || count(http.MethodGet) != before+1 {
		t.Fatalf("a 4xx is tried once: %v %d", err, count(http.MethodGet))
	}
	// A 200 whose body doesn't parse (cut short, a number where a string goes) is an *Error that
	// quotes nothing of it, read fresh or through the cache.
	for _, body := range []string{`{"values":{"FAKE":"fake-s3cr3t`, `{"values":{"FAKE":31337}}`} {
		bad := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { _, _ = w.Write([]byte(body)) }))
		for _, ttl := range []time.Duration{0, time.Minute} {
			_, err := (&Client{API: bad.URL, Token: "rlt_fake", Project: "prj_a", CacheTTL: ttl}).Values(context.Background(), "staging", "")
			if !errors.As(err, &e) || e.Code != "invalid" || e.Err != nil || strings.Contains(fmt.Sprintf("%v %#v", err, err), "s3cr3t") || strings.Contains(fmt.Sprintf("%v %#v", err, err), "31337") {
				t.Fatalf("a malformed 200 (cache %v): %#v", ttl, err)
			}
		}
		bad.Close()
	}
	// A body that stops short of its Content-Length is the client's *Error (`io`), and a read is
	// tried again.
	var cuts int
	cut := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		cuts++
		mu.Unlock()
		w.Header().Set("Content-Length", "100")
		_, _ = w.Write([]byte(`{"values":`))
	}))
	defer cut.Close()
	_, err = (&Client{API: cut.URL, Token: "rlt_fake", Project: "prj_a"}).Values(context.Background(), "staging", "")
	mu.Lock()
	tries := cuts
	mu.Unlock()
	if !errors.As(err, &e) || e.Code != "io" || e.Message != "roll secrets: the answer was cut off" || tries != 3 {
		t.Fatalf("a body cut short: %#v after %d tries", err, tries)
	}
}

func TestABoxSealedByRollOpensOnlyForItsContext(t *testing.T) {
	k := vectorPrivateKey(t)
	if PublicKey(k) != "B6N8vBQgk8i3VdwbEOhstCY3StFqqFPtC9_AsrhtHHw" {
		t.Fatal(PublicKey(k))
	}
	if plain, err := Open(fromRust, k, "roll-secrets:prj_fzuo337olof3:sdk-vector:app:web"); err != nil || string(plain) != `{"DATABASE_URL":"postgres://app:hunter2@db/main"}` {
		t.Fatalf("%q %v", plain, err)
	}
	if _, err := Open(fromRust, k, "roll-secrets:prj_fzuo337olof3:sdk-vector:app:api"); err == nil {
		t.Fatal("opened for another purpose")
	}
	if plain, err := Open(fromRustV2, k, sealContext("prj_fzuo337olof3", "sdk-vector", "/api/", " app:web")); err != nil || string(plain) != `{"DATABASE_URL":"postgres://app:hunter2@db/main"}` {
		t.Fatalf("%q %v", plain, err)
	}
	if _, err := Open(fromRustV2, k, sealContext("prj_fzuo337olof3", "sdk-vector", "", "app:web")); err == nil {
		t.Fatal("opened as another folder")
	}
	plain, err := Open(vectorBox, k, vectorContext)
	if err != nil || string(plain) != `{"DB_URL":"postgres://db/shop"}` {
		t.Fatalf("%q %v", plain, err)
	}
	if _, err := Open(vectorBox, k, "roll-secrets:prj_a:staging:app:web"); err == nil {
		t.Fatal("opened for another purpose")
	}
	other, _ := GenerateKey()
	if _, err := Open(vectorBox, other, vectorContext); err == nil {
		t.Fatal("opened with another key")
	}
}

// roll-seal-v2-p256: the vector @roll/secrets sealed (sdk/testdata/seal-v2-p256.json) to the P-256
// key whose secret is the bytes 1..32.
func TestAP256BoxOpensOnlyForItsContextAndKey(t *testing.T) {
	raw, err := os.ReadFile("../../testdata/seal-v2-p256.json")
	if err != nil {
		t.Fatal(err)
	}
	var v struct {
		PublicKey string            `json:"public_key"`
		Context   string            `json:"context"`
		Values    map[string]string `json:"values"`
		Sealed    Sealed            `json:"sealed"`
	}
	if err := json.Unmarshal(raw, &v); err != nil {
		t.Fatal(err)
	}
	secret := make([]byte, 32)
	for i := range secret {
		secret[i] = byte(i + 1)
	}
	k, err := ecdh.P256().NewPrivateKey(secret)
	if err != nil {
		t.Fatal(err)
	}
	if PublicKey(k) != v.PublicKey {
		t.Fatal(PublicKey(k))
	}
	plain, err := Open(v.Sealed, k, sealContext("prj_fzuo337olof3", "sdk-vector", "/api", "app:web"))
	var got map[string]string
	if err != nil || json.Unmarshal(plain, &got) != nil || got["DATABASE_URL"] != v.Values["DATABASE_URL"] {
		t.Fatalf("%q %v", plain, err)
	}
	if _, err := Open(v.Sealed, k, sealContext("prj_fzuo337olof3", "sdk-vector", "", "app:web")); err == nil {
		t.Fatal("opened as another folder")
	}
	// V is the curve: the box called V 1, or an X25519 key, opens nothing.
	if _, err := Open(Sealed{V: 1, EPK: v.Sealed.EPK, Nonce: v.Sealed.Nonce, CT: v.Sealed.CT}, k, v.Context); err == nil {
		t.Fatal("opened as v1")
	}
	if _, err := Open(v.Sealed, vectorPrivateKey(t), v.Context); err == nil {
		t.Fatal("opened with an X25519 key")
	}
	mine, err := GenerateKey(KeyOptions{P256: true})
	if err != nil || mine.Curve() != ecdh.P256() || len(PublicKey(mine)) != 87 {
		t.Fatalf("%v %v", mine, err)
	}
	if _, err := Open(v.Sealed, mine, v.Context); err == nil {
		t.Fatal("opened with another key")
	}
}

// rolld as the client sees it: a workload identity's login, whoami, values, a sealed resolve, and a
// digest that moves when the values change.
func TestAWorkloadLogsInReadsSealedValuesAndWatchesForChanges(t *testing.T) {
	var mu sync.Mutex
	digest, value, current, logins := "d1", "one", "rlt_workload", 0
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		auth := r.Header.Get("Authorization")
		write := func(v any) { _ = json.NewEncoder(w).Encode(v) }
		switch {
		case r.URL.Path == "/v1/secrets/login":
			var b map[string]string
			_ = json.NewDecoder(r.Body).Decode(&b)
			if b["identity"] != "idn_ci" || b["token"] != "the-oidc-token" {
				w.WriteHeader(http.StatusUnauthorized)
				write(map[string]string{"error": "no identity idn_ci takes this token", "code": "unauthorized"})
				return
			}
			logins++
			write(map[string]any{"token": current, "project": "prj_a", "expires_at": time.Now().Add(time.Hour).UnixMilli()})
		case auth != "Bearer "+current:
			w.WriteHeader(http.StatusUnauthorized)
		case r.URL.Path == "/v1/secrets/projects/prj_a/environments/production/digest":
			write(map[string]string{"digest": digest})
		case r.URL.Path == "/v1/secrets/projects/prj_a/environments/production/values/delta":
			// A claim holding A's stamp gets only A (and GONE's name): the rest stays as held.
			var b struct {
				Basis  string            `json:"basis"`
				Stamps map[string]string `json:"stamps"`
			}
			_ = json.NewDecoder(r.Body).Decode(&b)
			if b.Basis == "b1" && b.Stamps["A"] != "" && b.Stamps["B"] != "" {
				write(map[string]any{"delta": true, "digest": digest, "basis": "b1", "values": map[string]string{"A": value}, "removed": []string{"GONE"}, "stamps": map[string]string{"A": digest}, "problems": []any{}, "leases": []string{}})
				return
			}
			write(map[string]any{"delta": false, "digest": digest, "basis": "b1", "values": map[string]string{"A": value, "B": "kept", "GONE": "x"}, "stamps": map[string]string{"A": digest, "B": "s", "GONE": "s"}, "problems": []any{}, "leases": []string{}})
		case r.URL.Path == "/v1/secrets/projects/prj_a/environments/production/values":
			write(map[string]any{"values": map[string]string{"A": value}, "problems": []any{}, "leases": []string{}})
		case r.URL.Path == "/v1/secrets/projects/prj_a/environments/production/resolve":
			var b map[string]any
			_ = json.NewDecoder(r.Body).Decode(&b)
			if b["consumer"] != "app:web" || b["seal_to"] != PublicKey(vectorPrivateKey(t)) || b["seal_version"] != 2.0 {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			write(map[string]any{"sealed": vectorBox, "context": vectorContext, "problems": []any{}, "leases": []string{}, "dynamic": []string{}, "linked": []string{"DB_URL"}})
		case r.URL.Path == "/v1/secrets/projects/prj_a/environments/staging/resolve":
			// Something in between answers staging's resolve with production's box.
			write(map[string]any{"sealed": vectorBox, "context": vectorContext, "problems": []any{}, "leases": []string{}, "dynamic": []string{}, "linked": []string{}})
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer srv.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()

	t.Setenv("ROLL_API_URL", srv.URL)
	t.Setenv("ROLL_IDENTITY", "idn_ci")
	t.Setenv("ROLL_OIDC_TOKEN", "wrong")
	if _, err := FromEnv(ctx); err == nil || err.(*Error).Status != http.StatusUnauthorized {
		t.Fatalf("a token no identity takes: %v", err)
	}
	t.Setenv("ROLL_OIDC_TOKEN", "the-oidc-token")
	c, err := FromEnv(ctx)
	if err != nil {
		t.Fatal(err)
	}

	sealed, err := c.ResolveSealed(ctx, "production", "", "app:web", vectorPrivateKey(t))
	if err != nil || sealed.Values["DB_URL"] != "postgres://db/shop" || len(sealed.Linked) != 1 {
		t.Fatalf("%+v %v", sealed, err)
	}
	if v, err := c.ResolveSealed(ctx, "staging", "", "app:web", vectorPrivateKey(t)); err == nil || err.(*Error).Code != "sealed_context" {
		t.Fatalf("production's box opened as staging: %+v %v", v, err)
	}

	seen := make(chan string, 4)
	go func() {
		_ = c.Watch(ctx, "production", Watch{Every: 10 * time.Millisecond, OnChange: func(v *Values) error {
			// After a delta, what didn't change is still there and what's gone isn't.
			if _, gone := v.Values["GONE"]; v.Values["B"] != "kept" || (gone && v.Values["A"] != "one") {
				seen <- fmt.Sprintf("%v", v.Values)
				return nil
			}
			seen <- v.Values["A"]
			return nil
		}})
	}()
	if got := <-seen; got != "one" {
		t.Fatalf("first %q", got)
	}
	mu.Lock()
	digest, value = "d2", "two"
	mu.Unlock()
	if got := <-seen; got != "two" {
		t.Fatalf("after the change %q", got)
	}
	// The roll token stops working (revoked, ended): the client logs in again and keeps watching.
	mu.Lock()
	digest, value, current = "d3", "three", "rlt_workload2"
	mu.Unlock()
	if got := <-seen; got != "three" {
		t.Fatalf("after a new login %q", got)
	}
	mu.Lock()
	if logins != 2 {
		t.Fatalf("%d logins, not 2", logins)
	}
	mu.Unlock()
	select {
	case got := <-seen:
		t.Fatalf("an unchanged digest delivered %q again", got)
	case <-time.After(50 * time.Millisecond):
	}
}

// Values are kept for CacheTTL, revalidated with their digest (a 304 keeps them; here a rolld
// without delta reads), and never kept when they hold dynamic credentials.
func TestValuesAreCachedAndRevalidatedWithTheirDigest(t *testing.T) {
	var mu sync.Mutex
	digest, dynamic, value := "d1", []string{}, "1"
	var asked []string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		if strings.HasSuffix(r.URL.Path, "/values/delta") {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		tag := r.Header.Get("If-None-Match")
		asked = append(asked, tag)
		if r.URL.Query().Get("digest") != "1" {
			t.Errorf("no digest asked for: %s", r.URL.RawQuery)
		}
		w.Header().Set("ETag", `"`+digest+`"`)
		if tag == `"`+digest+`"` {
			w.WriteHeader(http.StatusNotModified)
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"values": map[string]string{"A": value}, "problems": []any{}, "leases": []string{}, "dynamic": dynamic, "linked": []string{}})
	}))
	defer srv.Close()
	clock := time.Unix(0, 0)
	c := &Client{API: srv.URL, Token: "rlt_x", Project: "prj_1", CacheTTL: 20 * time.Second, Now: func() time.Time { return clock }}
	ctx := context.Background()
	get := func() string {
		v, err := c.Values(ctx, "production", "")
		if err != nil {
			t.Fatal(err)
		}
		return v.Values["A"]
	}
	if get() != "1" || get() != "1" || len(asked) != 1 {
		t.Fatalf("within the TTL, from memory: %q", asked)
	}
	clock = clock.Add(25 * time.Second)
	if get() != "1" || len(asked) != 2 || asked[1] != `"d1"` {
		t.Fatalf("revalidated: %q", asked)
	}
	clock = clock.Add(25 * time.Second)
	mu.Lock()
	digest, dynamic, value = "d2", []string{"PW"}, "2"
	mu.Unlock()
	if get() != "2" || get() != "2" || len(asked) != 4 {
		t.Fatalf("a change, then dynamic credentials read every time: %q", asked)
	}
	// CacheSize: past it, the folder read longest ago goes.
	mu.Lock()
	dynamic = []string{}
	mu.Unlock()
	c = &Client{API: srv.URL, Token: "rlt_x", Project: "prj_1", CacheTTL: 20 * time.Second, CacheSize: 1, Now: func() time.Time { return clock }}
	for _, env := range []string{"production", "production", "staging", "production"} {
		if _, err := c.Values(ctx, env, ""); err != nil {
			t.Fatal(err)
		}
	}
	if len(asked) != 7 {
		t.Fatalf("one folder kept: %q", asked)
	}
}

// Transit sends bytes as base64 and decrypts back to the same bytes, as @roll/secrets' does.
func TestTransitSendsBase64AndDecryptsBackToTheSameBytes(t *testing.T) {
	var sent []map[string]any
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var b map[string]any
		_ = json.NewDecoder(r.Body).Decode(&b)
		b["path"] = r.URL.Path
		sent = append(sent, b)
		// A server that "encrypts" by echoing: enough to check the encoding both ways.
		if r.URL.Path == "/v1/secrets/projects/prj_1/transit/cards/encrypt" {
			_ = json.NewEncoder(w).Encode(map[string]string{"ciphertext": "roll:v1:" + b["plaintext"].(string)})
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]string{"plaintext": b["ciphertext"].(string)[len("roll:v1:"):]})
	}))
	defer srv.Close()
	cards := (&Client{API: srv.URL, Token: "rlt_x", Project: "prj_1"}).Transit("cards")
	ctx := context.Background()
	ct, err := cards.Encrypt(ctx, []byte("héllo ✓"), "order:42")
	if err != nil || sent[0]["plaintext"] != "aMOpbGxvIOKckw==" || sent[0]["context"] != "order:42" {
		t.Fatalf("sent %v (%v)", sent, err)
	}
	if got, err := cards.Decrypt(ctx, ct, "order:42"); err != nil || string(got) != "héllo ✓" {
		t.Fatalf("decrypted %q (%v)", got, err)
	}
	raw := []byte{0, 255, 128, 7}
	ct, _ = cards.Encrypt(ctx, raw, "")
	if got, _ := cards.Decrypt(ctx, ct, ""); string(got) != string(raw) || sent[2]["context"] != nil {
		t.Fatalf("bytes: %v, context %v", got, sent[2]["context"])
	}
}

// Set and Delete write one key and drop what CacheTTL kept; a protected environment's
// approval_required is an error without the value; WithoutDynamic leaves a dynamic key out.
func TestSetAndDeleteWriteOneKeyAndDropTheCache(t *testing.T) {
	var mu sync.Mutex
	stored, reads, generation, protected := map[string]string{"A": "1"}, 0, 0, false
	var writes []map[string]any
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		w.Header().Set("ETag", fmt.Sprintf(`"g%d"`, generation))
		answer := func(status int, v any) {
			w.WriteHeader(status)
			_ = json.NewEncoder(w).Encode(v)
		}
		if strings.HasSuffix(r.URL.Path, "/values/delta") {
			answer(404, map[string]string{"error": "no route"}) // a rolld without delta reads
			return
		}
		if strings.HasSuffix(r.URL.Path, "/values") {
			reads++
			// PW is a dynamic link's: dynamic=false leaves it out and names it.
			vals, leases := map[string]string{"PW": "fake-issued"}, []string{"lse_1"}
			if r.URL.Query().Get("dynamic") == "false" {
				vals, leases = map[string]string{}, []string{}
			}
			for k, v := range stored {
				vals[k] = v
			}
			answer(200, map[string]any{"values": vals, "problems": []any{}, "leases": leases, "dynamic": []string{"PW"}, "linked": []string{}})
			return
		}
		key := r.URL.Path[strings.LastIndex(r.URL.Path, "/")+1:]
		if r.URL.Query().Get("path") != "/api" {
			t.Errorf("path %q", r.URL.RawQuery)
		}
		if protected {
			answer(409, map[string]string{"error": "production is protected: open a change request", "code": "approval_required"})
			return
		}
		generation++
		change := map[string]any{"seq": generation, "environment": "production", "path": "/api", "kind": "write"}
		switch r.Method {
		case http.MethodPut:
			var b map[string]any
			_ = json.NewDecoder(r.Body).Decode(&b)
			writes = append(writes, b)
			stored[key] = b["value"].(string)
			answer(200, map[string]any{"change": change, "secret": map[string]any{"key": key, "version": 2}, "warnings": []string{}})
		case http.MethodDelete:
			if _, ok := stored[key]; !ok {
				answer(404, map[string]string{"error": "no secret " + key + " in production:/api"})
				return
			}
			delete(stored, key)
			answer(200, map[string]any{"change": change, "secret": nil, "warnings": []string{}})
		}
	}))
	defer srv.Close()
	c := &Client{API: srv.URL, Token: "rlt_x", Project: "prj_1", CacheTTL: time.Hour}
	ctx := context.Background()
	read := func() *Values {
		v, err := c.Values(ctx, "production", "", WithoutDynamic())
		if err != nil {
			t.Fatal(err)
		}
		return v
	}

	if v := read(); len(v.Values) != 1 || len(v.Leases) != 0 || len(v.Dynamic) != 1 || v.Dynamic[0] != "PW" {
		t.Fatalf("dynamic=false leaves the dynamic key out: %+v", v)
	}
	read()
	mu.Lock()
	if reads != 1 {
		t.Fatalf("and holds no credential, so it's kept: %d reads", reads)
	}
	mu.Unlock()

	comment := "made up"
	w, err := c.Set(ctx, "production", "/api", "B", "fake-value-1", SetOptions{Comment: &comment})
	if err != nil || w.Secret.Version != 2 || w.Change.Seq != 1 {
		t.Fatalf("%+v %v", w, err)
	}
	mu.Lock()
	if b := writes[0]; b["value"] != "fake-value-1" || b["comment"] != "made up" || b["link"] != nil || len(b) != 3 {
		t.Fatalf("body %v", b)
	}
	mu.Unlock()
	if read().Values["B"] != "fake-value-1" {
		t.Fatal("a set drops the cache")
	}

	if d, err := c.Delete(ctx, "production", "/api", "B"); err != nil || !d.Deleted || d.Change.Seq != 2 {
		t.Fatalf("%+v %v", d, err)
	}
	if _, ok := read().Values["B"]; ok {
		t.Fatal("a delete drops the cache")
	}
	if d, err := c.Delete(ctx, "production", "/api", "B"); err != nil || d.Deleted || d.Change != nil {
		t.Fatalf("a missing key is no change: %+v %v", d, err)
	}

	mu.Lock()
	protected = true
	mu.Unlock()
	_, err = c.Set(ctx, "production", "/api", "C", "fake-value-2", SetOptions{})
	var e *Error
	if !errors.As(err, &e) || e.Code != "approval_required" || e.Status != 409 || strings.Contains(fmt.Sprintf("%v %+v", err, e), "fake-value-2") {
		t.Fatalf("%#v", err)
	}
}

// Read-your-writes across regions: the newest well-formed `X-Roll-Seq` an answer carried goes back
// as `X-Roll-Min-Seq` on every later request; a malformed or smaller one never replaces it.
func TestAWriteSeqIsSentBackOnLaterReads(t *testing.T) {
	var mu sync.Mutex
	var sent []string
	answers := []string{"1" + strings.Repeat("0", 20), "7", "5", ""}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		n := len(sent)
		sent = append(sent, r.Header.Get("X-Roll-Min-Seq"))
		mu.Unlock()
		if n < len(answers) && answers[n] != "" {
			w.Header().Set("X-Roll-Seq", answers[n])
		}
		if r.Method == http.MethodPut {
			_, _ = w.Write([]byte(`{"change":null,"secret":{"key":"A","version":1},"warnings":[]}`))
			return
		}
		_, _ = w.Write([]byte(`{"values":{},"problems":[],"leases":[]}`))
	}))
	defer srv.Close()
	c := &Client{API: srv.URL, Token: "rlt_x", Project: "prj_1"}
	ctx := context.Background()
	if _, err := c.Values(ctx, "production", ""); err != nil {
		t.Fatal(err)
	}
	if _, err := c.Set(ctx, "production", "", "A", "fake-value", SetOptions{}); err != nil {
		t.Fatal(err)
	}
	for range 2 {
		if _, err := c.Values(ctx, "production", ""); err != nil {
			t.Fatal(err)
		}
	}
	mu.Lock()
	defer mu.Unlock()
	if want := []string{"", "", "7", "7"}; fmt.Sprint(sent) != fmt.Sprint(want) {
		t.Fatalf("X-Roll-Min-Seq sent %q, want %q", sent, want)
	}
}

// An answer's lists as rolld gives them, an export as text, and refusals as *Error with roll's
// code and message (the status when the body isn't roll's).
func TestAnswersExportsAndRefusalsAsRolldGivesThem(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		answer := func(status int, v any) {
			w.WriteHeader(status)
			_ = json.NewEncoder(w).Encode(v)
		}
		env := "/v1/secrets/projects/prj_1/environments/"
		switch r.URL.Path {
		case env + "production/values":
			if f := r.URL.Query().Get("format"); f == "json" {
				_, _ = w.Write(bytes.Repeat([]byte(" "), answerMax+1))
				return
			} else if f != "" {
				_, _ = fmt.Fprintf(w, "# %s resolve=%s\nA='fake'\n", f, r.URL.Query().Get("resolve"))
				return
			}
			if r.URL.Query().Get("resolve") == "false" {
				answer(200, map[string]any{"values": map[string]string{"A": "${development.FAKE}"}, "problems": []any{}, "leases": []string{}, "dynamic": []string{}, "linked": []string{}})
				return
			}
			answer(200, map[string]any{"values": map[string]string{"DB_HOST": "db.internal", "DB_PASSWORD": "fake-pw"}, "problems": []any{}, "leases": []string{}, "dynamic": []string{},
				"linked": []string{"DB_HOST", "DB_PASSWORD"}, "links": []map[string]string{{"name": "DB_HOST", "kind": "postgres", "ref": "pg_1"}, {"name": "DB_PASSWORD", "kind": "postgres", "ref": "pg_1"}},
				"plain": []string{"DB_HOST"}, "sensitive": []string{"DB_PASSWORD"}, "withheld": []string{"SIGNING_KEY"}})
		case env + "production/values/delta":
			// The delta route always resolves: a resolve=false read never asks it.
			answer(200, map[string]any{"delta": false, "digest": "d1", "values": map[string]string{"A": "fake-resolved"}, "problems": []any{}, "leases": []string{}, "dynamic": []string{}, "linked": []string{}, "stamps": map[string]string{}})
		case env + "previews/values":
			answer(403, map[string]string{"error": "whoever chose the reference can no longer reveal there", "code": "maker_unreachable"})
		case env + "gone/values":
			answer(410, map[string]string{"error": "the project was deleted", "code": "gone"})
		default:
			w.WriteHeader(http.StatusBadGateway)
			_, _ = w.Write([]byte("<html>upstream down</html>"))
		}
	}))
	defer srv.Close()
	c := &Client{API: srv.URL, Token: "rlt_x", Project: "prj_1"}
	ctx := context.Background()

	v, err := c.Values(ctx, "production", "")
	if err != nil || len(v.Links) != 2 || v.Links[0] != (Link{Name: "DB_HOST", Kind: "postgres", Ref: "pg_1"}) || fmt.Sprint(v.Plain, v.Sensitive, v.Withheld) != "[DB_HOST] [DB_PASSWORD] [SIGNING_KEY]" {
		t.Fatalf("%#v %+v %v", v.Links, v, err)
	}
	if text, err := c.Export(ctx, "production", "", "dotenv", Unresolved()); err != nil || text != "# dotenv resolve=false\nA='fake'\n" {
		t.Fatalf("%q %v", text, err)
	}
	// Past 16 MiB is an error, never a file cut short.
	if text, err := c.Export(ctx, "production", "", "json"); err == nil || text != "" {
		t.Fatalf("%d bytes %v", len(text), err)
	}
	cached := &Client{API: srv.URL, Token: "rlt_x", Project: "prj_1", CacheTTL: time.Hour}
	if v, err := cached.Values(ctx, "production", "", Unresolved()); err != nil || v.Values["A"] != "${development.FAKE}" {
		t.Fatalf("a kept resolve=false read: %+v %v", v, err)
	}
	for env, want := range map[string]Error{
		"previews": {Status: 403, Code: "maker_unreachable", Message: "whoever chose the reference can no longer reveal there"},
		"gone":     {Status: 410, Code: "gone", Message: "the project was deleted"},
		"down":     {Status: 502, Message: "502 Bad Gateway"},
	} {
		_, err := c.Values(ctx, env, "")
		var e *Error
		if !errors.As(err, &e) || *e != want {
			t.Fatalf("%s: %#v", env, err)
		}
	}
}

// A Values, a Client, a TOTP code or AWS credentials printed or logged show no value, token,
// code or key.
func TestPrintingNeverShowsAValueOrTheToken(t *testing.T) {
	v := Values{Values: map[string]string{"DB_PASSWORD": "fake-pw-not-real"}}
	c := &Client{API: "https://api.roll.example", Token: "rlt_fake_token_not_real", Project: "prj_1"}
	code := TOTP{Code: "fake-code-not-real", ExpiresAt: 60_000, Period: 30}
	aws := AWSCredentials{AccessKeyID: "fake-id", SecretAccessKey: "fake-secret-not-real", SessionToken: "fake-session-not-real"}
	var logged strings.Builder
	log := slog.New(slog.NewJSONHandler(&logged, nil))
	log.Info("x", "values", v, "code", code, "aws", aws, "p", &code)
	printed := []string{logged.String()}
	for _, x := range []any{v, &v, c, code, &code, aws, &aws} {
		for _, verb := range []string{"%v", "%+v", "%#v", "%s", "%d", "%q"} {
			printed = append(printed, fmt.Sprintf(verb, x))
		}
	}
	for _, s := range printed {
		if strings.Contains(s, "not-real") {
			t.Fatalf("printed a secret: %s", s)
		}
	}
	if !strings.Contains(fmt.Sprint(v), "DB_PASSWORD") {
		t.Fatalf("keys should still show: %s", fmt.Sprint(v))
	}
}

// One key's record (A its own, B a link's through the base) and A's value, stored as a reference
// that resolve=true follows, after a login whose OIDC token comes from a source.
func TestAKeysRecordAndStoredValueAfterALoginFromATokenSource(t *testing.T) {
	var mu sync.Mutex
	logins, valueReads := 0, 0
	records := map[string]any{
		"A": map[string]any{"key": "A", "path": "/api", "type": "shared", "version": 3, "comment": "made up", "tags": []string{}, "link": nil, "source": map[string]string{"kind": "own"}},
		"B": map[string]any{"key": "B", "path": "/api", "type": "shared", "version": 1, "comment": "", "link": map[string]string{"kind": "postgres", "ref": "pg_1", "field": "url", "mode": "live"}, "source": map[string]string{"kind": "base", "environment": "development"}},
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		answer := func(status int, v any) {
			w.WriteHeader(status)
			_ = json.NewEncoder(w).Encode(v)
		}
		if r.URL.Path == "/v1/secrets/login" {
			var b map[string]string
			_ = json.NewDecoder(r.Body).Decode(&b)
			if b["identity"] != "idn_ci" || b["token"] != "fake-oidc" {
				answer(401, map[string]string{"error": "no identity idn_ci takes this token"})
				return
			}
			logins++
			answer(200, map[string]any{"token": "rlt_reads", "project": "prj_a", "expires_at": time.Now().Add(time.Hour).UnixMilli()})
			return
		}
		key, ok := strings.CutPrefix(r.URL.Path, "/v1/secrets/projects/prj_a/environments/staging/secrets/")
		if !ok || r.Header.Get("Authorization") != "Bearer rlt_reads" || r.URL.Query().Get("path") != "/api" {
			answer(401, map[string]string{"error": "who"})
			return
		}
		if key == "A/value" {
			valueReads++
			v := "fake-resolved"
			if r.URL.Query().Get("resolve") == "false" {
				v = "${development.FAKE_URL}"
			}
			answer(200, map[string]any{"value": v, "problems": []any{}})
			return
		}
		if rec, ok := records[key]; ok {
			answer(200, rec)
			return
		}
		answer(404, map[string]string{"error": "no secret " + key + " in staging:/api"})
	}))
	defer srv.Close()
	ctx := context.Background()

	sourced := 0
	c, err := LoginWithIdentity(ctx, srv.URL, "idn_ci", func(context.Context) (string, error) { sourced++; return "fake-oidc", nil })
	if err != nil || sourced != 1 || logins != 1 || c.Project != "prj_a" {
		t.Fatalf("the source gives the login its OIDC token: %v %d %d", err, sourced, logins)
	}
	c.CacheTTL = time.Hour

	a, err := c.Secret(ctx, "staging", "/api", "A")
	if err != nil || a.Version != 3 || a.Comment != "made up" || a.LinkKind != "" || a.Source.Kind != "own" {
		t.Fatalf("%+v %v", a, err)
	}
	b, err := c.Secret(ctx, "staging", "/api", "B")
	if err != nil || b.LinkKind != "postgres" || b.Source != (Source{Kind: "base", Environment: "development"}) {
		t.Fatalf("a link shows its kind only: %+v %v", b, err)
	}
	if s, err := c.Secret(ctx, "staging", "/api", "NOPE"); s != nil || err != nil {
		t.Fatalf("a missing key is nil: %+v %v", s, err)
	}

	for range 2 {
		if v, err := c.StoredValue(ctx, "staging", "/api", "A"); err != nil || v != "${development.FAKE_URL}" {
			t.Fatalf("the reference as written: %q %v", v, err)
		}
	}
	if valueReads != 2 {
		t.Fatalf("never kept, whatever CacheTTL says: %d reads", valueReads)
	}
	var e *Error
	if _, err := c.StoredValue(ctx, "staging", "/api", "NOPE"); !errors.As(err, &e) || e.Status != 404 {
		t.Fatalf("%v", err)
	}
}

// A watch whose values read fails after the digest moved waits before asking again (here a 429's
// Retry-After), rather than going digest, values, failure as fast as the round trip allows.
func TestAWatchWaitsAfterAFailedRead(t *testing.T) {
	var mu sync.Mutex
	digest, limited := "d1", false
	var digests, reads []time.Time
	var refused time.Time // the first 429
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		switch {
		case strings.HasSuffix(r.URL.Path, "/digest"):
			digests = append(digests, time.Now())
			_ = json.NewEncoder(w).Encode(map[string]string{"digest": digest})
		case strings.HasSuffix(r.URL.Path, "/values/delta"), strings.HasSuffix(r.URL.Path, "/values"):
			reads = append(reads, time.Now())
			if limited {
				if refused.IsZero() {
					refused = time.Now()
				}
				w.Header().Set("Retry-After", "1")
				w.WriteHeader(http.StatusTooManyRequests)
				_ = json.NewEncoder(w).Encode(map[string]string{"error": "too many reads", "code": "rate_limited"})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"delta": false, "digest": digest, "values": map[string]string{"A": digest}, "problems": []any{}, "leases": []string{}})
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer srv.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	c := &Client{API: srv.URL, Token: "rlt_test", Project: "prj_1"}
	seen := make(chan string, 4)
	errs := make(chan error, 4)
	go func() {
		_ = c.Watch(ctx, "staging", Watch{Every: 5 * time.Millisecond, OnChange: func(v *Values) error { seen <- v.Values["A"]; return nil }, OnError: func(err error) {
			select {
			case errs <- err:
			default:
			}
		}})
	}()
	if got := <-seen; got != "d1" {
		t.Fatalf("first %q", got)
	}
	mu.Lock()
	digest, limited = "d2", true
	mu.Unlock()
	if err := <-errs; err.(*Error).Status != http.StatusTooManyRequests || err.(*Error).RetryAfter != time.Second {
		t.Fatalf("%#v", err)
	}
	time.Sleep(600 * time.Millisecond)
	mu.Lock()
	for _, at := range digests {
		if at.After(refused) {
			mu.Unlock()
			t.Fatal("asked again before Retry-After")
		}
	}
	limited = false
	mu.Unlock()
	if got := <-seen; got != "d2" {
		t.Fatalf("after the wait %q", got)
	}
	mu.Lock()
	defer mu.Unlock()
	if waited := reads[len(reads)-1].Sub(refused); waited < 950*time.Millisecond {
		t.Fatalf("read again after %v", waited)
	}
}

// A change whose read doesn't resolve (a link briefly down) is read again after a backoff until it
// does, though the digest doesn't move again, as `roll run --watch` does.
func TestAWatchReadsAChangeThatDidntResolveAgain(t *testing.T) {
	var mu sync.Mutex
	digest, broken := "d1", false
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		switch {
		case strings.HasSuffix(r.URL.Path, "/digest"):
			_ = json.NewEncoder(w).Encode(map[string]string{"digest": digest})
		case strings.HasSuffix(r.URL.Path, "/values/delta"):
			if broken {
				broken = false
				_ = json.NewEncoder(w).Encode(map[string]any{"delta": false, "digest": digest, "values": map[string]string{}, "problems": []any{map[string]string{"key": "DB_PASSWORD", "problem": "the link didn't answer"}}, "leases": []string{}})
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"delta": false, "digest": digest, "values": map[string]string{"DB_PASSWORD": "fake-" + digest}, "problems": []any{}, "leases": []string{}})
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer srv.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	c := &Client{API: srv.URL, Token: "rlt_test", Project: "prj_1"}
	seen := make(chan string, 4)
	errs := make(chan error, 4)
	go func() {
		_ = c.Watch(ctx, "staging", Watch{Every: 50 * time.Millisecond, OnChange: func(v *Values) error { seen <- v.Values["DB_PASSWORD"]; return nil }, OnError: func(err error) { errs <- err }})
	}()
	if got := <-seen; got != "fake-d1" {
		t.Fatalf("first %q", got)
	}
	mu.Lock()
	digest, broken = "d2", true
	mu.Unlock()
	var e *Error
	if err := <-errs; !errors.As(err, &e) || e.Code != "unresolved" {
		t.Fatalf("%#v", err)
	}
	select {
	case got := <-seen:
		if got != "fake-d2" {
			t.Fatalf("after the backoff %q", got)
		}
	case <-ctx.Done():
		t.Fatal("the change was never read again")
	}
}
