set -e; rm -rf ~/apps/dj; mkdir -p ~/apps/dj; cd ~/apps/dj; PY=~/apps/py/bin; $PY/django-admin startproject site1 .; mkdir shopapp; $PY/python manage.py startapp shopapp shopapp 2>/dev/null || true
cat >> site1/__init__.py <<'P'
import pymysql; pymysql.version_info = (2, 2, 7, "final", 0); pymysql.__version__ = "2.2.7"; pymysql.install_as_MySQLdb()
P
cat >> site1/settings.py <<'P'
INSTALLED_APPS += ["shopapp"]; DATABASES = {"default": {"ENGINE": "django.db.backends.mysql", "NAME": "django", "USER": "django", "PASSWORD": "app-pw", "HOST": "127.0.0.1", "PORT": "3307"}}; USE_TZ = True
P
cat > shopapp/models.py <<'P'
from django.db import models
class Cat(models.Model):
    name = models.CharField(max_length=50, unique=True); up = models.ForeignKey("self", null=True, on_delete=models.SET_NULL)
class Item(models.Model):
    cat = models.ForeignKey(Cat, on_delete=models.CASCADE, related_name="items"); sku = models.SlugField(); price = models.DecimalField(max_digits=9, decimal_places=2); n = models.PositiveIntegerField(default=0); on = models.BooleanField(default=True); at = models.DateTimeField(auto_now_add=True); day = models.DateField(null=True); d = models.DurationField(null=True); x = models.JSONField(default=dict); u = models.UUIDField(null=True); b = models.BinaryField(null=True); f = models.FloatField(null=True); tags = models.ManyToManyField("Tag")
    class Meta: constraints = [models.CheckConstraint(condition=models.Q(n__gte=0), name="n_pos"), models.UniqueConstraint(fields=["cat", "sku"], name="cat_sku")]; indexes = [models.Index(fields=["-price", "n"], name="price_n")]
class Tag(models.Model): t = models.CharField(max_length=20, db_index=True)
P
M="$PY/python manage.py"; $M makemigrations shopapp; $M migrate; $M migrate; sed -i 's/max_length=20, db_index=True/max_length=40, default="q"/; s/n = models.PositiveIntegerField(default=0)/qty = models.BigIntegerField(default=1)/; s/n__gte/qty__gte/; s/"n"\], name="price_n"/"qty"], name="price_n"/' shopapp/models.py
cat > shopapp/migrations/0002_more.py <<'P'
from django.db import migrations, models
class Migration(migrations.Migration):
    dependencies = [("shopapp", "0001_initial")]
    operations = [migrations.RemoveConstraint("item", "n_pos"), migrations.RenameField("item", "n", "qty"), migrations.AlterField("item", "qty", models.BigIntegerField(default=1)), migrations.AlterField("tag", "t", models.CharField(max_length=40, default="q")), migrations.AddField("tag", "z", models.IntegerField(null=True)), migrations.RemoveField("tag", "z"), migrations.RenameIndex("item", new_name="price_q", old_name="price_n")]
P
$M migrate; $M inspectdb > /dev/null; $M check --database default; DJANGO_SUPERUSER_PASSWORD=pw $M createsuperuser --noinput --username root --email r@x.io
cat > run.py <<'P'
from shopapp.models import *; from django.db.models import *; from django.db.models.functions import *; from django.db import transaction, connection; import datetime, uuid
from django.contrib.auth.models import User; from django.test import Client; from django.conf import settings; settings.ALLOWED_HOSTS = ["*"]
c = Cat.objects.create(name="a"); c2 = Cat.objects.create(name="b", up=c); t = Tag.objects.create(t="x")
i = Item.objects.create(cat=c, sku="s1", price="9.99", x={"k": [1, {"z": "é"}]}, day=datetime.date(2024, 5, 6), d=datetime.timedelta(hours=1), u=uuid.UUID(int=7), b=b"\x00\x01", f=.1); i.tags.add(t); Item.objects.bulk_create([Item(cat=c2, sku=f"b{n}", price=n) for n in range(3)])
list(Item.objects.filter(price__gt=1, cat__name__icontains="A").select_related("cat").prefetch_related("tags").order_by("-price")[:5]); list(Cat.objects.annotate(n=Count("items"), s=Sum("items__price"), m=Max("items__at")).filter(n__gt=0).values()); list(Item.objects.filter(x__k__0=1)); list(Item.objects.filter(x__k__1__z="é")); list(Item.objects.filter(sku__regex="^b", sku__startswith="b", day__isnull=True)); list(Item.objects.filter(day__year=2024, at__date__gte="2020-01-01"))
list(Item.objects.annotate(r=Window(RowNumber(), partition_by="cat", order_by="price"), mo=TruncMonth("at"), l=Lower("sku"), cc=Concat("sku", Value("-"), "cat__name")).values("r", "l", "cc", "mo")); Item.objects.aggregate(Avg("price"), StdDev("price"), n=Count("cat", distinct=True)); Item.objects.filter(cat=c2).update(qty=F("qty") + 1, price=Case(When(sku="b1", then=Value(__import__("decimal").Decimal(5))), default=F("price"))); Item.objects.get_or_create(sku="n", cat=c, defaults={"price": 1}); Item.objects.update_or_create(sku="n", cat=c, defaults={"price": 2}); Cat.objects.bulk_create([Cat(name="a")], update_conflicts=True, update_fields=["name"]); Cat.objects.bulk_create([Cat(name="a")], ignore_conflicts=True)
list(Cat.objects.filter(Exists(Item.objects.filter(cat=OuterRef("pk"), price__gte=2)))); list(Item.objects.values_list("id").union(Tag.objects.values_list("id"))); list(Item.objects.dates("at", "month")); list(Item.objects.exclude(tags__t="x").distinct()); Item.objects.exists(); Item.objects.in_bulk([1, 2]); list(Item.objects.raw("SELECT * FROM shopapp_item WHERE id = %s", [1]))
with transaction.atomic():
    list(Item.objects.select_for_update(skip_locked=True).filter(pk=1))
    with transaction.atomic(): c2.delete()
w = Client(); assert w.login(username="root", password="pw"); print([w.get(p).status_code for p in ("/admin/", "/admin/auth/user/", "/admin/auth/user/1/change/", "/admin/auth/user/?q=roo&is_staff__exact=1")]); print("OK")
P
$M shell < run.py; $M dbshell --help >/dev/null; $M clearsessions; $M sqlflush >/dev/null; $M flush --noinput; $M migrate shopapp zero
