//! Data types: of columns and variables, and those of CAST.

use super::*;

const GEOMETRIES: &[(Kw, GeometryType)] = &[
    (Kw::GEOMETRY, GeometryType::Geometry),
    (Kw::POINT, GeometryType::Point),
    (Kw::LINESTRING, GeometryType::LineString),
    (Kw::POLYGON, GeometryType::Polygon),
    (Kw::MULTIPOINT, GeometryType::MultiPoint),
    (Kw::MULTILINESTRING, GeometryType::MultiLineString),
    (Kw::MULTIPOLYGON, GeometryType::MultiPolygon),
    (Kw::GEOMETRYCOLLECTION, GeometryType::GeometryCollection),
    (Kw::GEOMCOLLECTION, GeometryType::GeometryCollection),
];

impl Parser<'_> {
    /// `(n)`, if it is there.
    fn length(&mut self) -> Res<Option<u64>> {
        if self.at(Tok::LParen) { self.in_parens(Self::number).map(Some) } else { Ok(None) }
    }

    /// `(n)`: a width, or fractional digits.
    pub fn digits(&mut self) -> Res<Option<u32>> {
        if self.at(Tok::LParen) { self.in_parens(Self::number32).map(Some) } else { Ok(None) }
    }

    /// `(m, d)`, and with `alone` `(m)`.
    fn precision(&mut self, alone: bool) -> Res<(Option<u32>, Option<u32>)> {
        if !self.at(Tok::LParen) {
            return Ok((None, None));
        }
        self.in_parens(|p| {
            let precision = p.number32()?;
            let scale = if alone && p.at(Tok::RParen) {
                None
            } else {
                p.expect(Tok::Comma)?;
                Some(p.number32()?)
            };
            Ok((Some(precision), scale))
        })
    }

    /// `SIGNED`, `UNSIGNED` and `ZEROFILL`, which means unsigned too.
    fn sign(&mut self) -> (bool, bool) {
        let (mut unsigned, mut zerofill) = (false, false);
        while let Some(kw) = self.eat_any(&[Kw::SIGNED, Kw::UNSIGNED, Kw::ZEROFILL]) {
            unsigned |= kw != Kw::SIGNED;
            zerofill |= kw == Kw::ZEROFILL;
        }
        (unsigned, zerofill)
    }

    fn geometry(&mut self) -> Option<GeometryType> {
        let (_, kind) = GEOMETRIES.iter().find(|(kw, _)| self.at_kw(*kw))?;
        self.advance();
        Some(*kind)
    }

    /// `VARYING` after CHAR and its kind.
    fn varying(&mut self) -> bool {
        self.eat_kw(Kw::VARYING)
    }

    pub fn data_type(&mut self) -> Res<DataType> {
        let start = self.tok.start;
        let mut national = false;
        let Tok::Kw(kw) = self.tok.kind else { return Err(self.error()) };
        let kind = if let Some(kind) = self.geometry() {
            TypeKind::Geometry(kind)
        } else {
            self.advance();
            match kw {
                Kw::TINYINT | Kw::INT1 => self.int(IntSize::Tiny)?,
                Kw::SMALLINT | Kw::INT2 => self.int(IntSize::Small)?,
                Kw::MEDIUMINT | Kw::INT3 | Kw::MIDDLEINT => self.int(IntSize::Medium)?,
                Kw::INT | Kw::INTEGER | Kw::INT4 => self.int(IntSize::Int)?,
                Kw::BIGINT | Kw::INT8 => self.int(IntSize::Big)?,
                Kw::BOOL | Kw::BOOLEAN => {
                    TypeKind::Int { size: IntSize::Tiny, width: Some(1), unsigned: false, zerofill: false }
                }
                Kw::SERIAL => TypeKind::Int { size: IntSize::Big, width: None, unsigned: true, zerofill: false },
                Kw::DECIMAL | Kw::DEC | Kw::NUMERIC | Kw::FIXED => {
                    let (precision, scale) = self.precision(true)?;
                    let (unsigned, zerofill) = self.sign();
                    TypeKind::Decimal { precision, scale, unsigned, zerofill }
                }
                Kw::REAL if self.mode.real_as_float => self.float(false)?,
                Kw::DOUBLE | Kw::FLOAT8 | Kw::REAL => {
                    if kw == Kw::DOUBLE {
                        self.eat_kw(Kw::PRECISION);
                    }
                    self.float(true)?
                }
                Kw::FLOAT | Kw::FLOAT4 => self.float(false)?,
                Kw::BIT => TypeKind::Bit(self.digits()?),
                Kw::DATE => TypeKind::Date,
                Kw::TIME => TypeKind::Time(self.digits()?),
                Kw::DATETIME => TypeKind::DateTime(self.digits()?),
                Kw::TIMESTAMP => TypeKind::Timestamp(self.digits()?),
                Kw::YEAR | Kw::SQL_TSI_YEAR => {
                    if self.length()?.is_some_and(|n| n != 4) {
                        return Err(ParseError::new(1818, "HY000", "Invalid display width. Use YEAR instead."));
                    }
                    self.sign();
                    TypeKind::Year
                }
                Kw::CHAR | Kw::CHARACTER => {
                    if self.varying() {
                        TypeKind::VarChar(self.in_parens(Self::number)?)
                    } else {
                        TypeKind::Char(self.length()?)
                    }
                }
                Kw::NCHAR | Kw::NATIONAL | Kw::NVARCHAR => {
                    national = true;
                    self.national(kw)?
                }
                Kw::VARCHAR | Kw::VARCHARACTER => TypeKind::VarChar(self.in_parens(Self::number)?),
                Kw::BINARY => TypeKind::Binary(self.length()?),
                Kw::VARBINARY => TypeKind::VarBinary(self.in_parens(Self::number)?),
                Kw::TINYTEXT => TypeKind::TinyText,
                Kw::TEXT => TypeKind::Text(self.length()?),
                Kw::MEDIUMTEXT => TypeKind::MediumText,
                Kw::LONGTEXT => TypeKind::LongText,
                Kw::TINYBLOB => TypeKind::TinyBlob,
                Kw::BLOB => TypeKind::Blob(self.length()?),
                Kw::MEDIUMBLOB => TypeKind::MediumBlob,
                Kw::LONGBLOB => TypeKind::LongBlob,
                Kw::LONG => {
                    if self.eat_kw(Kw::VARBINARY) {
                        TypeKind::MediumBlob
                    } else {
                        if self.eat_any(&[Kw::CHAR, Kw::CHARACTER]).is_some() {
                            self.expect_kw(Kw::VARYING)?;
                        } else {
                            let _ = self.eat_any(&[Kw::VARCHAR, Kw::VARCHARACTER]);
                        }
                        TypeKind::MediumText
                    }
                }
                Kw::ENUM => TypeKind::Enum(self.members()?),
                Kw::SET => TypeKind::Set(self.members()?),
                Kw::JSON => TypeKind::Json,
                _ => return Err(self.error_at(start)),
            }
        };
        let mut charset = None;
        let mut collate = None;
        if national {
            let utf8 = Ident { name: "utf8mb3".to_owned(), span: self.since(start) };
            charset =
                Some(if self.eat_kw(Kw::BINARY) { Charset::NamedBinary(Some(utf8)) } else { Charset::Named(utf8) });
        } else if is_text(&kind) {
            charset = self.charset_of_type()?;
        }
        if self.eat_kw(Kw::COLLATE) {
            collate = Some(self.charset_name()?);
        }
        Ok(DataType { kind, charset, collate, span: self.since(start) })
    }

    fn int(&mut self, size: IntSize) -> Res<TypeKind> {
        let width = self.digits()?;
        let (unsigned, zerofill) = self.sign();
        Ok(TypeKind::Int { size, width, unsigned, zerofill })
    }

    /// DOUBLE takes both digits or none; FLOAT(p) says how many bits it needs.
    fn float(&mut self, double: bool) -> Res<TypeKind> {
        let (precision, scale) = self.precision(!double)?;
        let digits = precision.zip(scale);
        let (unsigned, zerofill) = self.sign();
        if double || digits.is_none() && precision.is_some_and(|p| p > 24) {
            return Ok(TypeKind::Double { digits, unsigned, zerofill });
        }
        Ok(TypeKind::Float { digits, unsigned, zerofill })
    }

    /// After `NCHAR`, `NATIONAL` or `NVARCHAR`.
    fn national(&mut self, kw: Kw) -> Res<TypeKind> {
        let varying = match kw {
            Kw::NVARCHAR => true,
            Kw::NCHAR => self.varying() || self.eat_any(&[Kw::VARCHAR, Kw::VARCHARACTER]).is_some(),
            _ => match self.expect_any(&[Kw::CHAR, Kw::CHARACTER, Kw::VARCHAR, Kw::VARCHARACTER])? {
                Kw::CHAR | Kw::CHARACTER => self.varying(),
                _ => true,
            },
        };
        Ok(if varying { TypeKind::VarChar(self.in_parens(Self::number)?) } else { TypeKind::Char(self.length()?) })
    }

    fn members(&mut self) -> Res<Vec<Vec<u8>>> {
        self.in_parens(|p| {
            p.list(|p| match p.tok.kind {
                Tok::Hex | Tok::Bit => match p.literal()? {
                    Literal::Hex { value, .. } | Literal::Bit { value, .. } => Ok(value.into()),
                    _ => Err(p.error()),
                },
                _ => p.string(),
            })
        })
    }

    /// `CHARACTER SET x BINARY`, `BINARY`, `ASCII`, `UNICODE`, `BYTE` after a character type.
    fn charset_of_type(&mut self) -> Res<Option<Charset>> {
        let short = |p: &mut Self| {
            p.eat_any(&[Kw::ASCII, Kw::UNICODE, Kw::BYTE]).map(|kw| match kw {
                Kw::ASCII => "latin1",
                Kw::UNICODE => "ucs2",
                _ => "binary",
            })
        };
        if let Some(name) = short(self) {
            // `ASCII BINARY`
            if name != "binary" && self.eat_kw(Kw::BINARY) {
                return Ok(Some(Charset::NamedBinary(Some(self.made_ident(name)))));
            }
            return Ok(Some(Charset::Short(name)));
        }
        if self.eat_charset()? {
            let name = self.charset_name()?;
            return Ok(Some(if self.eat_kw(Kw::BINARY) {
                Charset::NamedBinary(Some(name))
            } else {
                Charset::Named(name)
            }));
        }
        if self.eat_kw(Kw::BINARY) {
            if let Some(name) = short(self) {
                return Ok(Some(Charset::NamedBinary(Some(self.made_ident(name)))));
            }
            let name = if self.eat_charset()? { Some(self.charset_name()?) } else { None };
            return Ok(Some(Charset::NamedBinary(name)));
        }
        Ok(None)
    }

    /// A name the last token stands for.
    fn made_ident(&self, name: &str) -> Ident {
        Ident { name: name.to_owned(), span: Span::new(self.last_end, self.last_end) }
    }

    /// A character set, or `ASCII` and `UNICODE`, which stand for one.
    pub fn charset_or_alias(&mut self) -> Res<Ident> {
        match self.eat_any(&[Kw::ASCII, Kw::UNICODE]) {
            Some(kw) => Ok(self.made_ident(if kw == Kw::ASCII { "latin1" } else { "ucs2" })),
            None => self.charset_name(),
        }
    }

    pub fn cast_type(&mut self) -> Res<CastType> {
        let start = self.tok.start;
        let Tok::Kw(kw) = self.tok.kind else { return Err(self.error()) };
        if kw != Kw::GEOMETRY
            && let Some(kind) = self.geometry()
        {
            return Ok(CastType::Geometry(kind));
        }
        self.advance();
        Ok(match kw {
            Kw::BINARY => CastType::Binary(self.length()?),
            Kw::CHAR | Kw::CHARACTER => {
                let length = self.length()?;
                // BINARY after a set changes nothing here, and the set `binary` makes it bytes.
                let charset = match self.charset_of_type()? {
                    Some(Charset::Named(name) | Charset::NamedBinary(Some(name))) => Some(name),
                    Some(Charset::Short(name)) => Some(self.made_ident(name)),
                    Some(Charset::NamedBinary(None)) | None => None,
                };
                match charset {
                    Some(name) if name.name.eq_ignore_ascii_case("binary") => CastType::Binary(length),
                    charset => CastType::Char { length, charset: charset.map(Charset::Named) },
                }
            }
            Kw::NCHAR | Kw::NATIONAL => {
                if kw == Kw::NATIONAL {
                    self.expect_any(&[Kw::CHAR, Kw::CHARACTER])?;
                }
                let length = self.length()?;
                CastType::Char { length, charset: Some(Charset::Named(self.made_ident("utf8mb3"))) }
            }
            Kw::SIGNED | Kw::UNSIGNED => {
                let _ = self.eat_any(&[Kw::INT, Kw::INTEGER, Kw::INT4]);
                if kw == Kw::SIGNED { CastType::Signed } else { CastType::Unsigned }
            }
            Kw::DATE => CastType::Date,
            Kw::YEAR | Kw::SQL_TSI_YEAR => CastType::Year,
            Kw::TIME => CastType::Time(self.digits()?),
            Kw::DATETIME => CastType::DateTime(self.digits()?),
            Kw::DECIMAL | Kw::DEC => {
                let (precision, scale) = self.precision(true)?;
                CastType::Decimal { precision: precision.or(Some(10)), scale: scale.or(Some(0)) }
            }
            Kw::DOUBLE | Kw::FLOAT8 => {
                self.eat_kw(Kw::PRECISION);
                CastType::Double
            }
            Kw::REAL if !self.mode.real_as_float => CastType::Double,
            Kw::REAL => CastType::Float,
            Kw::FLOAT | Kw::FLOAT4 => {
                let bits = self.digits()?.unwrap_or(0);
                if bits > 53 {
                    let message = format!("Too-big precision {bits} specified for 'CAST'. Maximum is 53.");
                    return Err(ParseError::new(1426, "42000", message));
                }
                if bits > 24 { CastType::Double } else { CastType::Float }
            }
            Kw::JSON => CastType::Json,
            _ => return Err(self.error_at(start)),
        })
    }
}

fn is_text(kind: &TypeKind) -> bool {
    use TypeKind::*;
    matches!(kind, Char(_) | VarChar(_) | TinyText | Text(_) | MediumText | LongText | Enum(_) | Set(_))
}
