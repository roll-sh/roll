package secrets

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"strings"
	"sync"
	"testing"
	"time"
)

// The cases every client checks (sdk/testdata/lease-schedule.json).
func TestTheRenewalScheduleMatchesEveryClients(t *testing.T) {
	raw, err := os.ReadFile("../../testdata/lease-schedule.json")
	if err != nil {
		t.Fatal(err)
	}
	var f struct {
		Renew []struct {
			End *int64 `json:"end"`
			Now int64  `json:"now"`
			In  *int64 `json:"in"`
		} `json:"renew"`
		Retry []struct {
			Failures   int     `json:"failures"`
			End        *int64  `json:"end"`
			Now        int64   `json:"now"`
			RetryAfter *int64  `json:"retry_after"`
			Random     float64 `json:"random"`
			In         *int64  `json:"in"`
		} `json:"retry"`
		Retryable []struct {
			Status int  `json:"status"`
			Retry  bool `json:"retry"`
			Reread bool `json:"reread"`
		} `json:"retryable"`
	}
	if err := json.Unmarshal(raw, &f); err != nil {
		t.Fatal(err)
	}
	or0 := func(p *int64) int64 {
		if p == nil {
			return 0
		}
		return *p
	}
	check := func(name string, got int64, ok bool, want *int64) {
		t.Helper()
		if ok != (want != nil) || (ok && got != *want) {
			t.Errorf("%s: got %d (%v), want %v", name, got, ok, want)
		}
	}
	for _, c := range f.Renew {
		got, ok := renewIn(or0(c.End), c.Now, renewEveryMs)
		check("renew", got, ok, c.In)
	}
	for _, c := range f.Retry {
		got, ok := retryIn(c.Failures, or0(c.End), c.Now, or0(c.RetryAfter), c.Random)
		check("retry", got, ok, c.In)
	}
	for _, c := range f.Retryable {
		if retryable(c.Status) != c.Retry {
			t.Errorf("retryable(%d) != %v", c.Status, c.Retry)
		}
		if rereads(c.Status) != c.Reread {
			t.Errorf("rereads(%d) != %v", c.Status, c.Reread)
		}
	}
}

// A watch renews a lease at two thirds of the life the answer says it has left (not at once, nor
// at RenewEvery), and with RevokeOnStop revokes the lease a change replaced and the last one.
func TestAWatchRenewsBeforeTheEndAndRevokesOnStop(t *testing.T) {
	var mu sync.Mutex
	n, digest := 1, "d1"
	var renewed []time.Time
	var revoked []string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		write := func(v any) { _ = json.NewEncoder(w).Encode(v) }
		lease := "lse_" + string(rune('0'+n))
		switch {
		case strings.HasSuffix(r.URL.Path, "/digest"):
			write(map[string]string{"digest": digest})
		case strings.HasSuffix(r.URL.Path, "/values"):
			write(map[string]any{"values": map[string]string{"API_KEY": "fake-key-" + lease}, "problems": []any{}, "leases": []string{lease}, "lease_ends": map[string]int64{lease: time.Now().Add(1500 * time.Millisecond).UnixMilli()}})
		case strings.HasSuffix(r.URL.Path, "/renew"):
			renewed = append(renewed, time.Now())
			write(map[string]any{"id": lease, "expires_at": time.Now().Add(10 * time.Minute).UnixMilli()})
		case r.Method == http.MethodDelete:
			revoked = append(revoked, r.URL.Path[strings.LastIndex(r.URL.Path, "/")+1:])
			w.WriteHeader(http.StatusNoContent)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	}))
	defer srv.Close()
	c := &Client{API: srv.URL, Token: "rlt_fake", Project: "prj_a", InsecureHTTP: true}
	c.noDelta.Store(true)
	ctx, cancel := context.WithCancel(context.Background())
	seen := make(chan struct{}, 4)
	done := make(chan error)
	began := time.Now()
	go func() {
		done <- c.Watch(ctx, "staging", Watch{Every: 5 * time.Millisecond, RenewEvery: 10 * time.Millisecond, RevokeOnStop: true, OnChange: func(*Values) error { seen <- struct{}{}; return nil }})
	}()
	<-seen
	wait := func(what string, ok func() bool) {
		t.Helper()
		for start := time.Now(); ; time.Sleep(5 * time.Millisecond) {
			mu.Lock()
			yes := ok()
			mu.Unlock()
			if yes {
				return
			}
			if time.Since(start) > 5*time.Second {
				t.Fatal("timed out waiting for " + what)
			}
		}
	}
	wait("a renewal", func() bool { return len(renewed) == 1 })
	time.Sleep(100 * time.Millisecond)
	mu.Lock()
	if d := renewed[0].Sub(began); d < 900*time.Millisecond {
		t.Fatalf("renewed after %v: not at two thirds of its 1.5 s", d)
	}
	if len(renewed) != 1 {
		t.Fatalf("renewed %d times: the renewal's answer said when it ends", len(renewed))
	}
	n, digest = 2, "d2"
	mu.Unlock()
	<-seen
	wait("the replaced lease's revocation", func() bool { return len(revoked) == 1 })
	cancel()
	<-done
	if strings.Join(revoked, ",") != "lse_1,lse_2" {
		t.Fatalf("revoked %v", revoked)
	}
}
