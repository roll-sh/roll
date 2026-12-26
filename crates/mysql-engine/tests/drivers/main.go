// go-sql-driver/mysql: text and binary rows, contexts that end a query, errors, transactions, pool.
package main

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"os"
	"strings"
	"sync"
	"time"

	"github.com/go-sql-driver/mysql"
)

func show(name string, v ...any) {
	for i, x := range v {
		if b, ok := x.([]byte); ok {
			v[i] = fmt.Sprintf("%x", b)
		}
	}
	fmt.Println(name, fmt.Sprintf("%#v", v)[len("[]interface {}"):])
}
func fail(name string, err error) {
	var e *mysql.MySQLError
	if errors.As(err, &e) {
		show(name, e.Number, string(e.SQLState[:]), e.Message)
	} else {
		show(name, fmt.Sprint(err))
	}
}
func rows(db *sql.DB, name, q string, args ...any) {
	r, err := db.Query(q, args...)
	if err != nil {
		fail(name, err)
		return
	}
	defer r.Close()
	types, _ := r.ColumnTypes()
	for _, t := range types {
		n, isNull := t.Nullable()
		l, isLong := t.Length()
		p, s, isDec := t.DecimalSize()
		show(name+" column", t.Name(), t.DatabaseTypeName(), n, isNull, l, isLong, p, s, isDec, fmt.Sprint(t.ScanType()))
	}
	for r.Next() {
		v := make([]any, len(types))
		p := make([]any, len(types))
		for i := range v {
			p[i] = &v[i]
		}
		if err := r.Scan(p...); err != nil {
			show(name, err.Error())
			return
		}
		out := []string{}
		for _, x := range v {
			if b, ok := x.([]byte); ok {
				x = string(b)
			}
			out = append(out, fmt.Sprintf("%T:%v", x, x))
		}
		show(name, strings.Join(out, " | "))
	}
	if r.Err() != nil {
		fail(name, r.Err())
	}
}

func main() {
	cfg := mysql.NewConfig()
	cfg.User, cfg.Passwd, cfg.Net, cfg.Addr, cfg.DBName, cfg.ParseTime = "driver", "p@ss:w/ord", "tcp", os.Args[1]+":"+os.Args[2], os.Args[3], true
	bad := *cfg
	bad.Passwd = "no"
	db, _ := sql.Open("mysql", bad.FormatDSN())
	fail("wrong password", db.Ping())
	db, _ = sql.Open("mysql", cfg.FormatDSN())
	fail("ping", db.Ping())
	rows(db, "text", "SELECT * FROM types ORDER BY id")
	rows(db, "binary", "SELECT * FROM types WHERE id < ? ORDER BY id", 9)
	rows(db, "params", "SELECT ?, ?, ?, ?, ?, ?", int64(-1), uint64(18446744073709551615), 1.5, "é😀", []byte{0, 255}, nil)
	rows(db, "error", "SELECT * FROM nope WHERE a = ?", 1)
	res, err := db.Exec("INSERT INTO types (vc) VALUES (?), (?)", "g1", "g2")
	fail("insert", err)
	n, _ := res.RowsAffected()
	id, _ := res.LastInsertId()
	show("inserted", n, id > 3)
	_, err = db.Exec("INSERT INTO types (vc) VALUES ('g1')")
	fail("duplicate", err)
	tx, _ := db.BeginTx(context.Background(), &sql.TxOptions{Isolation: sql.LevelReadCommitted})
	tx.Exec("DELETE FROM types WHERE vc LIKE 'g%'")
	var c int
	tx.QueryRow("SELECT COUNT(*) FROM types WHERE vc LIKE 'g%'").Scan(&c)
	tx.Rollback()
	var after int
	db.QueryRow("SELECT COUNT(*) FROM types WHERE vc LIKE 'g%'").Scan(&after)
	show("transaction", c, after)
	db.Exec("DELETE FROM types WHERE vc LIKE 'g%'")
	ro, err := db.BeginTx(context.Background(), &sql.TxOptions{ReadOnly: true})
	fail("read only", err)
	_, err = ro.Exec("DELETE FROM types")
	fail("write in it", err)
	ro.Rollback()
	ctx, stop := context.WithTimeout(context.Background(), 300*time.Millisecond)
	_, err = db.ExecContext(ctx, "DO SLEEP(5)")
	stop()
	fail("timeout", err)
	st, err := db.Prepare("SELECT ? + 1")
	fail("prepare", err)
	var wg sync.WaitGroup
	sum, mu := 0, sync.Mutex{}
	for i := 0; i < 50; i++ {
		wg.Add(1)
		go func() { defer wg.Done(); var v int; st.QueryRow(i).Scan(&v); mu.Lock(); sum += v; mu.Unlock() }()
	}
	wg.Wait()
	show("concurrent", sum)
	big := strings.Repeat("x", 17<<20)
	db.QueryRow("SELECT LENGTH(?)", big).Scan(&c)
	show("big", c)
	cfg.MultiStatements, cfg.InterpolateParams = true, true
	d2, _ := sql.Open("mysql", cfg.FormatDSN())
	r, err := d2.Query("SELECT 1; SELECT 2")
	fail("multi", err)
	for more := true; more; more = r.NextResultSet() {
		for r.Next() {
			r.Scan(&c)
			show("set", c)
		}
	}
	r.Close()
	rows(d2, "interpolated", "SELECT ?, ?", "it's", 5)
}
