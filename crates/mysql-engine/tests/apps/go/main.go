package main

import (
	"fmt"
	"time"

	"gorm.io/driver/mysql"
	"gorm.io/gorm"
	"gorm.io/gorm/clause"
)

type User struct {
	gorm.Model
	Name    string `gorm:"size:100;index:idx_name,priority:1"`
	Email   *string `gorm:"uniqueIndex;size:190"`
	Age     uint8  `gorm:"default:18;check:age >= 0"`
	Balance float64
	Data    []byte
	Orders  []Order
	Tags    []Tag `gorm:"many2many:user_tags"`
}
type Order struct {
	ID     uint64
	UserID uint
	Total  float64 `gorm:"type:decimal(10,2);comment:sum"`
	At     time.Time `gorm:"precision:6"`
	Note   string `gorm:"size:50;index"`
}
type Tag struct {
	ID   uint
	Name string `gorm:"size:30;unique"`
}
type User2 struct {
	ID   uint
	Name string `gorm:"size:200;not null;default:'z'"`
	Nick string `gorm:"size:20"`
}

func (User2) TableName() string { return "users" }

func must(err error) {
	if err != nil {
		panic(err)
	}
}

func main() {
	db, err := gorm.Open(mysql.Open("gorm:app-pw@tcp(127.0.0.1:3307)/gorm?charset=utf8mb4&parseTime=True&loc=UTC"), &gorm.Config{})
	must(err)
	raw, _ := db.DB()
	raw.SetMaxOpenConns(1)
	must(db.AutoMigrate(&User{}, &Order{}, &Tag{}))
	must(db.AutoMigrate(&User{}, &Order{}, &Tag{}))
	must(db.AutoMigrate(&User2{}))
	m := db.Migrator()
	fmt.Println(m.HasTable("users"), m.HasColumn(&User{}, "name"), m.HasIndex(&User{}, "idx_name"), m.CurrentDatabase())
	m.GetTables()
	m.ColumnTypes(&User{})
	m.GetIndexes(&User{})
	must(m.RenameColumn(&User2{}, "nick", "nn"))
	must(m.DropColumn(&User2{}, "nn"))
	must(m.DropIndex(&Order{}, "Note"))
	must(m.CreateIndex(&Order{}, "Note"))
	e := "a@x.io"
	u := User{Name: "A", Email: &e, Data: []byte{0, 255}, Orders: []Order{{Total: 1.5, At: time.Unix(0, 0)}, {Total: 2, At: time.Unix(9, 5000)}}, Tags: []Tag{{Name: "x"}, {Name: "y"}}}
	must(db.Create(&u).Error)
	must(db.CreateInBatches([]User{{Name: "B"}, {Name: "C"}, {Name: "D"}}, 2).Error)
	var us []User
	must(db.Preload("Orders", "total > ?", 1).Preload("Tags").Where("name IN ?", []string{"A", "B"}).Or("age > ?", 90).Order("id desc").Limit(5).Offset(0).Find(&us).Error)
	must(db.Joins("JOIN orders ON orders.user_id = users.id").Distinct("users.id", "users.name").Find(&us).Error)
	must(db.First(&u, 1).Error)
	must(db.Model(&u).Updates(map[string]any{"age": gorm.Expr("age + ?", 1), "name": "AA"}).Error)
	must(db.Clauses(clause.OnConflict{UpdateAll: true}).Create(&Tag{ID: 1, Name: "xx"}).Error)
	must(db.Clauses(clause.OnConflict{DoNothing: true}).Create(&Tag{Name: "xx"}).Error)
	var r []map[string]any
	must(db.Model(&User{}).Select("age, count(*) as n, max(created_at) as m").Group("age").Having("n > 0").Find(&r).Error)
	must(db.Transaction(func(tx *gorm.DB) error {
		must(tx.Clauses(clause.Locking{Strength: "UPDATE"}).First(&u, 1).Error)
		tx.Transaction(func(t2 *gorm.DB) error { t2.Delete(&User{}, 2); return fmt.Errorf("back") })
		return tx.Model(&u).Association("Tags").Clear()
	}))
	must(db.Delete(&User{}, 3).Error)
	must(db.Unscoped().Where("deleted_at IS NOT NULL").Delete(&User{}).Error)
	var n int64
	must(db.Model(&User{}).Count(&n).Error)
	must(m.DropTable("user_tags"))
	fmt.Println(n, "OK")
}
