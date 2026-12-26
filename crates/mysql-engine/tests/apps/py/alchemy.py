import datetime as dt, decimal
from sqlalchemy import *
from sqlalchemy import inspect
from sqlalchemy.orm import *
from sqlalchemy.dialects.mysql import insert, LONGTEXT, TINYINT, ENUM
e = create_engine("mysql+pymysql://sqlalchemy:app-pw@127.0.0.1:3307/sqlalchemy?charset=utf8mb4", pool_size=1, pool_pre_ping=True)
class Base(DeclarativeBase): pass
class U(Base):
    __tablename__ = "users"; __table_args__ = (CheckConstraint("age >= 0", name="ck_age"), Index("ix_name_age", "name", "age"), {"mysql_engine": "InnoDB", "comment": "people"})
    id: Mapped[int] = mapped_column(primary_key=True); name: Mapped[str] = mapped_column(String(50), unique=True, comment="n"); age: Mapped[int] = mapped_column(server_default="0")
    j = Column(JSON); at = Column(DateTime, server_default=func.now()); big = Column(LONGTEXT); t = Column(TINYINT(1)); k = Column(ENUM("a", "b")); n = Column(Numeric(10, 3)); f = Column(Float); lb = Column(LargeBinary); posts: Mapped[list["P"]] = relationship(back_populates="user", cascade="all, delete-orphan")
class P(Base):
    __tablename__ = "posts"; id: Mapped[int] = mapped_column(BigInteger, primary_key=True); user_id: Mapped[int] = mapped_column(ForeignKey("users.id", ondelete="CASCADE")); title: Mapped[str] = mapped_column(String(80)); d = Column(Date); user: Mapped[U] = relationship(back_populates="posts")
Base.metadata.create_all(e); Base.metadata.create_all(e)
with e.begin() as c: c.execute(text("CREATE VIEW v AS SELECT id, name FROM users"))
i = inspect(e)
print(i.get_schema_names(), i.get_table_names(), i.get_view_names(), i.get_view_definition("v"), i.default_schema_name, i.has_table("users"), i.has_table("nope"), i.get_table_options("users"), i.get_table_comment("users"))
for t in ("users", "posts"): print(i.get_columns(t), i.get_pk_constraint(t), i.get_foreign_keys(t), i.get_indexes(t), i.get_unique_constraints(t), i.get_check_constraints(t))
m = MetaData(); m.reflect(e, views=True)
with Session(e) as s:
    s.add_all([U(name="a", age=3, j={"x": [1, None]}, n=decimal.Decimal("1.5"), f=0.1, lb=b"\x00\xff", posts=[P(title="p", d=dt.date(2024, 2, 29)), P(title="q")]), U(name="b")]); s.commit()
    s.scalars(select(U).options(selectinload(U.posts)).where(U.name.in_(["a", "b"])).order_by(U.id)).all(); s.scalars(select(U).options(joinedload(U.posts))).unique().all()
    s.execute(select(U.name, func.count(P.id), func.row_number().over(order_by=U.id)).outerjoin(P).group_by(U.id).having(func.count(P.id) >= 0)).all()
    s.execute(insert(U).values(name="a", age=9).on_duplicate_key_update(age=text("VALUES(age) + 1"))); s.execute(update(U).where(U.name.like("b%")).values(age=U.age + 1)); u = s.get(U, 1, with_for_update=True); s.delete(u); s.commit()
    with s.begin_nested(): s.add(U(name="c"))
    s.execute(select(U.id).union(select(P.id))).all(); q = select(U).cte("q"); s.execute(select(q.c.id).limit(1).offset(1)).all(); s.execute(select(extract("year", U.at), func.json_extract(U.j, "$.x"))).all(); s.rollback()
from alembic.migration import MigrationContext; from alembic.autogenerate import compare_metadata; from alembic.operations import Operations
with e.begin() as c:
    x = MigrationContext.configure(c, opts={"compare_type": True, "compare_server_default": True}); print(compare_metadata(x, Base.metadata)); x._ensure_version_table(); o = Operations(x)
    o.add_column("users", Column("nick", String(20), server_default="z")); o.alter_column("users", "nick", new_column_name="nn", existing_type=String(20), type_=String(30), nullable=False); o.create_index("ix_nn", "users", ["nn"]); o.drop_index("ix_nn", "users"); o.drop_column("users", "nn"); o.create_unique_constraint("uq_t", "posts", ["title"]); o.drop_constraint("uq_t", "posts", type_="unique")
import pandas as pd
pd.DataFrame({"a": [1, 2], "b": ["x", None], "c": [1.5, 2.5]}).to_sql("frame", e, if_exists="replace"); print(pd.read_sql("SELECT * FROM frame", e)); Base.metadata.drop_all(e, tables=[P.__table__]); print("OK")
