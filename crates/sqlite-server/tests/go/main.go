// What applications do with libSQL's Go client and database/sql: go run . <url> <token>
package main

import (
	"bytes"
	"context"
	"database/sql"
	"fmt"
	"log"
	"math"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/tursodatabase/libsql-client-go/libsql"
)

func must(err error) {
	if err != nil {
		log.Output(2, err.Error())
		os.Exit(1)
	}
}

func same(got, want any) {
	if fmt.Sprint(got) != fmt.Sprint(want) {
		log.Output(2, fmt.Sprintf("got %v, not %v", got, want))
		os.Exit(1)
	}
}

func fails(err error, says string) {
	if err == nil || !strings.Contains(err.Error(), says) {
		log.Output(2, fmt.Sprintf("got %v, not an error that says %q", err, says))
		os.Exit(1)
	}
}

func main() {
	log.SetFlags(log.Lshortfile)
	connector, err := libsql.NewConnector(os.Args[1], libsql.WithAuthToken(os.Args[2]))
	must(err)
	db := sql.OpenDB(connector)
	// (A database has 32 connections: the pool waits here, not there.)
	db.SetMaxOpenConns(16)
	must(db.Ping())
	count := func(table string) (n int64) {
		must(db.QueryRow("SELECT count(*) FROM " + table).Scan(&n))
		return n
	}

	// A migration: several statements at once.
	_, err = db.Exec(`CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT UNIQUE NOT NULL, score REAL, photo BLOB, born DATETIME, active BOOLEAN);
		CREATE TABLE posts (id INTEGER PRIMARY KEY, author INTEGER NOT NULL REFERENCES users (id), title TEXT); -- the end`)
	must(err)

	// Every kind of value, there and back.
	born := time.Date(1815, 12, 10, 1, 2, 3, 456000000, time.UTC)
	for _, id := range []int64{1, math.MaxInt64, math.MinInt64} {
		for _, score := range []float64{0, 0.1, -1e300} {
			photo := []byte{0, 1, 254, 255}
			r, err := db.Exec("INSERT INTO users VALUES (?, ?, ?, ?, ?, ?)", id, "é'\n\"", score, photo, born, true)
			must(err)
			last, _ := r.LastInsertId()
			affected, _ := r.RowsAffected()
			same([]int64{last, affected}, []int64{id, 1})
			var u struct {
				id     int64
				email  string
				score  float64
				photo  []byte
				born   time.Time
				active bool
			}
			must(db.QueryRow("SELECT * FROM users WHERE id = :id AND email = :email", sql.Named("id", id), sql.Named("email", "é'\n\"")).Scan(&u.id, &u.email, &u.score, &u.photo, &u.born, &u.active))
			same([]any{u.id, u.score, u.active, u.born.Equal(born), bytes.Equal(u.photo, photo)}, []any{id, score, true, true, true})
			_, err = db.Exec("DELETE FROM users")
			must(err)
		}
	}
	var none sql.NullString
	var empty []byte
	must(db.QueryRow("SELECT ?, ?", nil, []byte{}).Scan(&none, &empty))
	same([]any{none.Valid, len(empty)}, []any{false, 0})

	// Prepared, and read row by row.
	insert, err := db.Prepare("INSERT INTO users (id, email) VALUES (?, ?)")
	must(err)
	for i := 1; i <= 3; i++ {
		_, err = insert.Exec(i, fmt.Sprintf("%d@example.com", i))
		must(err)
	}
	rows, err := db.Query("SELECT id, email FROM users ORDER BY id")
	must(err)
	for n := 1; rows.Next(); n++ {
		var id int
		var email string
		must(rows.Scan(&id, &email))
		same(email, fmt.Sprintf("%d@example.com", id))
	}
	must(rows.Err())

	// SQLite's own words. (The client passes on nothing else: no code.)
	_, err = db.Exec("INSERT INTO users (email) VALUES ('1@example.com')")
	fails(err, "UNIQUE constraint failed: users.email")
	_, err = db.Exec("INSERT INTO nowhere VALUES (1)")
	fails(err, "no such table: nowhere")
	// Several statements aren't one: what came before the error stays.
	_, err = db.Exec("INSERT INTO posts VALUES (1, 1, 'kept'); INSERT INTO posts VALUES (1, 1, 'twice')")
	fails(err, "UNIQUE constraint failed: posts.id")
	same(count("posts"), 1)

	// A transaction goes on after a statement that failed, and is all or nothing.
	tx, err := db.Begin()
	must(err)
	_, err = tx.Exec("INSERT INTO posts VALUES (2, 1, 'two')")
	must(err)
	_, err = tx.Exec("INSERT INTO posts VALUES (2, 1, 'again')")
	fails(err, "UNIQUE")
	same(count("posts"), 1)
	must(tx.Commit())
	same(count("posts"), 2)
	tx, err = db.Begin()
	must(err)
	_, err = tx.Exec("DELETE FROM posts")
	must(err)
	must(tx.Rollback())
	same(count("posts"), 2)

	// Many at once.
	var all sync.WaitGroup
	for i := range 100 {
		all.Add(1)
		go func() {
			defer all.Done()
			_, err := db.Exec("INSERT INTO posts (author, title) VALUES (?, ?)", 1, i)
			must(err)
		}()
	}
	all.Wait()
	same(count("posts"), 102)
	// Transactions that read what they then change: one that writes begins as a writer, so that they take turns.
	for range 20 {
		all.Add(1)
		go func() {
			defer all.Done()
			c, err := db.Conn(context.Background())
			must(err)
			defer c.Close()
			_, err = c.ExecContext(context.Background(), "BEGIN IMMEDIATE")
			must(err)
			var score float64
			must(c.QueryRowContext(context.Background(), "SELECT coalesce(score, 0) FROM users WHERE id = 1").Scan(&score))
			_, err = c.ExecContext(context.Background(), "UPDATE users SET score = ? WHERE id = 1", score+1)
			must(err)
			_, err = c.ExecContext(context.Background(), "COMMIT")
			must(err)
		}()
	}
	all.Wait()
	var score float64
	must(db.QueryRow("SELECT score FROM users WHERE id = 1").Scan(&score))
	same(score, 20)

	// A query that is given up, one that was slow to be read, and a pool that nobody used for longer than a stream lives.
	ctx, cancel := context.WithTimeout(context.Background(), 300*time.Millisecond)
	defer cancel()
	_, err = db.ExecContext(ctx, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s")
	fails(err, "deadline exceeded")
	time.Sleep(11 * time.Second)
	same(count("posts"), 102)
	// A transaction that is left alone for too long is over, says so, and leaves nothing.
	tx, err = db.Begin()
	must(err)
	_, err = tx.Exec("DELETE FROM posts")
	must(err)
	time.Sleep(6 * time.Second)
	_, err = tx.Exec("INSERT INTO posts VALUES (1000, 1, 'late')")
	fails(err, "stream isn't there any more")
	if tx.Commit() == nil {
		log.Fatal("a transaction that was over was committed")
	}
	same(count("posts"), 102)
	must(db.Close())
	fmt.Println("ok")
}
