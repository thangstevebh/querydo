//! Columns and values. Dates and times are written from the server's own counts, as SQL Server
//! writes them in text, so no value goes through a calendar library.

use qd_core::{Column, OtherValue, Row, Value};
use tiberius::numeric::Numeric;
use tiberius::time::{Date, DateTime, DateTime2, DateTimeOffset, SmallDateTime, Time};
use tiberius::{
    ColumnData, ColumnFlag, FixedLenType, MetaDataColumn, TokenRow, TypeInfo, VarLenType,
};

/// The length of `(max)` types.
const MAX: usize = 0xFFFF;
/// Days from 0001-01-01 (`date`, `datetime2`) and from 1900-01-01 (`datetime`) to 1970-01-01.
const DAYS_FROM_YEAR_ONE: i64 = 719_162;
const DAYS_FROM_1900: i64 = 25_567;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Decoder {
    Plain,
    /// `sql_variant`: the value in text, as [`Value::Other`].
    Variant,
    /// A CLR type (`geography`, `geometry`, `hierarchyid`): its bytes in hex.
    Udt(String),
}

pub(crate) fn column(column: &MetaDataColumn<'_>) -> (Column, Decoder) {
    let type_name = type_name(&column.base.ty);
    let decoder = match &column.base.ty {
        TypeInfo::Udt(_) => Decoder::Udt(type_name.clone()),
        TypeInfo::VarLenSized(cx) if cx.r#type() == VarLenType::SSVariant => Decoder::Variant,
        _ => Decoder::Plain,
    };
    (
        Column {
            name: column.col_name.to_string(),
            type_name,
            nullable: Some(column.base.flags.contains(ColumnFlag::Nullable)),
            origin: None,
        },
        decoder,
    )
}

pub(crate) fn row(decoders: &[Decoder], row: TokenRow<'static>) -> Row {
    row.into_iter()
        .zip(decoders)
        .map(|(data, decoder)| decoder.decode(data))
        .collect()
}

impl Decoder {
    pub(crate) fn decode(&self, data: ColumnData<'static>) -> Value {
        let value = value(data);
        match (self, value) {
            (_, Value::Null) => Value::Null,
            (Self::Plain, value) => value,
            (Self::Variant, value) => other("sql_variant", text(value)),
            (Self::Udt(name), value) => other(name, text(value)),
        }
    }
}

/// The type as SQL Server writes it in a column definition.
pub(crate) fn type_name(ty: &TypeInfo) -> String {
    let name = match ty {
        TypeInfo::FixedLen(ty) => match ty {
            FixedLenType::Null => "null",
            FixedLenType::Int1 => "tinyint",
            FixedLenType::Bit => "bit",
            FixedLenType::Int2 => "smallint",
            FixedLenType::Int4 => "int",
            FixedLenType::Int8 => "bigint",
            FixedLenType::Datetime4 => "smalldatetime",
            FixedLenType::Datetime => "datetime",
            FixedLenType::Float4 => "real",
            FixedLenType::Float8 => "float",
            FixedLenType::Money4 => "smallmoney",
            FixedLenType::Money => "money",
        },
        TypeInfo::VarLenSized(cx) => {
            let len = cx.len();
            match cx.r#type() {
                VarLenType::Guid => "uniqueidentifier",
                VarLenType::Intn => match len {
                    1 => "tinyint",
                    2 => "smallint",
                    8 => "bigint",
                    _ => "int",
                },
                VarLenType::Bitn => "bit",
                VarLenType::Floatn if len == 4 => "real",
                VarLenType::Floatn => "float",
                VarLenType::Money if len == 4 => "smallmoney",
                VarLenType::Money => "money",
                VarLenType::Datetimen if len == 4 => "smalldatetime",
                VarLenType::Datetimen => "datetime",
                VarLenType::Daten => "date",
                // The scale travels in the length.
                VarLenType::Timen => return format!("time({len})"),
                VarLenType::Datetime2 => return format!("datetime2({len})"),
                VarLenType::DatetimeOffsetn => return format!("datetimeoffset({len})"),
                VarLenType::BigVarBin => return sized("varbinary", len),
                VarLenType::BigVarChar => return sized("varchar", len),
                VarLenType::BigBinary => return format!("binary({len})"),
                VarLenType::BigChar => return format!("char({len})"),
                // Lengths of Unicode types count bytes, two to a character.
                VarLenType::NVarchar if len == MAX => "nvarchar(max)",
                VarLenType::NVarchar => return format!("nvarchar({})", len / 2),
                VarLenType::NChar => return format!("nchar({})", len / 2),
                VarLenType::Decimaln => "decimal",
                VarLenType::Numericn => "numeric",
                VarLenType::Xml => "xml",
                VarLenType::Udt => "udt",
                VarLenType::Text => "text",
                VarLenType::NText => "ntext",
                VarLenType::Image => "image",
                VarLenType::SSVariant => "sql_variant",
            }
        }
        TypeInfo::VarLenSizedPrecision {
            ty,
            precision,
            scale,
            ..
        } => {
            let name = if *ty == VarLenType::Numericn {
                "numeric"
            } else {
                "decimal"
            };
            return format!("{name}({precision},{scale})");
        }
        TypeInfo::Xml { .. } => "xml",
        TypeInfo::Udt(info) if info.schema_name.eq_ignore_ascii_case("sys") => {
            return info.type_name.clone();
        }
        TypeInfo::Udt(info) => return format!("{}.{}", info.schema_name, info.type_name),
    };
    name.to_owned()
}

fn sized(name: &str, len: usize) -> String {
    if len == MAX {
        format!("{name}(max)")
    } else {
        format!("{name}({len})")
    }
}

fn value(data: ColumnData<'static>) -> Value {
    match data {
        ColumnData::U8(n) => n.map_or(Value::Null, |n| Value::Int(n.into())),
        ColumnData::I16(n) => n.map_or(Value::Null, |n| Value::Int(n.into())),
        ColumnData::I32(n) => n.map_or(Value::Null, |n| Value::Int(n.into())),
        ColumnData::I64(n) => n.map_or(Value::Null, Value::Int),
        ColumnData::F32(n) => n.map_or(Value::Null, Value::Float32),
        ColumnData::F64(n) => n.map_or(Value::Null, Value::Float64),
        ColumnData::Bit(b) => b.map_or(Value::Null, Value::Bool),
        ColumnData::String(s) => s.map_or(Value::Null, |s| Value::Text(s.into_owned())),
        // SQL Server writes a uniqueidentifier in capitals.
        ColumnData::Guid(g) => g.map_or(Value::Null, |g| {
            Value::Uuid(g.hyphenated().to_string().to_ascii_uppercase())
        }),
        ColumnData::Binary(b) => b.map_or(Value::Null, |b| Value::Bytes(b.into_owned())),
        ColumnData::Numeric(n) => n.map_or(Value::Null, |n| Value::Decimal(decimal(n))),
        ColumnData::Xml(x) => x.map_or(Value::Null, |x| Value::Text(x.into_owned().into_string())),
        ColumnData::DateTime(d) => d.map_or(Value::Null, |d| Value::Timestamp(datetime(d))),
        ColumnData::SmallDateTime(d) => {
            d.map_or(Value::Null, |d| Value::Timestamp(smalldatetime(d)))
        }
        ColumnData::Time(t) => t.map_or(Value::Null, |t| Value::Time(time(t))),
        ColumnData::Date(d) => d.map_or(Value::Null, |d| Value::Date(date(d))),
        ColumnData::DateTime2(d) => d.map_or(Value::Null, |d| Value::Timestamp(datetime2(d))),
        ColumnData::DateTimeOffset(d) => {
            d.map_or(Value::Null, |d| Value::TimestampTz(datetimeoffset(d)))
        }
    }
}

/// Every digit, the scale's count of them after the point: `decimal(10,0)` has none.
fn decimal(n: Numeric) -> String {
    let value = n.value();
    let scale = usize::from(n.scale());
    let sign = if value < 0 { "-" } else { "" };
    let digits = value.unsigned_abs().to_string();
    if scale == 0 {
        return format!("{sign}{digits}");
    }
    let digits = format!("{digits:0>width$}", width = scale + 1);
    let (whole, fraction) = digits.split_at(digits.len() - scale);
    format!("{sign}{whole}.{fraction}")
}

fn date(d: Date) -> String {
    day(i64::from(d.days()) - DAYS_FROM_YEAR_ONE)
}

/// `hh:mm:ss` and the scale's count of fraction digits, as `time(n)` writes itself.
fn time(t: Time) -> String {
    clock(u128::from(t.increments()), t.scale())
}

fn datetime2(d: DateTime2) -> String {
    format!("{} {}", date(d.date()), time(d.time()))
}

/// The server sends the moment in UTC and the offset of the local time it was written in.
fn datetimeoffset(d: DateTimeOffset) -> String {
    let utc = d.datetime2();
    let scale = utc.time().scale();
    let per_second = 10_i128.pow(u32::from(scale));
    let per_day = 86_400 * per_second;
    let offset = i128::from(d.offset());
    let local = (i128::from(utc.date().days()) - i128::from(DAYS_FROM_YEAR_ONE)) * per_day
        + i128::from(utc.time().increments())
        + offset * 60 * per_second;
    let days = local.div_euclid(per_day);
    let increments = local.rem_euclid(per_day);
    let sign = if offset < 0 { '-' } else { '+' };
    let offset = offset.unsigned_abs();
    format!(
        "{} {} {sign}{:02}:{:02}",
        day(days as i64),
        clock(increments as u128, scale),
        offset / 60,
        offset % 60
    )
}

/// Three digits of milliseconds, rounded as SQL Server rounds its 1/300 s ticks: `.000`,
/// `.003`, `.007`.
fn datetime(d: DateTime) -> String {
    let millis = (u128::from(d.seconds_fragments()) * 10 + 1) / 3;
    format!(
        "{} {}",
        day(i64::from(d.days()) - DAYS_FROM_1900),
        clock(millis, 3)
    )
}

/// Counts whole minutes.
fn smalldatetime(d: SmallDateTime) -> String {
    let minutes = u128::from(d.seconds_fragments());
    format!(
        "{} {}",
        day(i64::from(d.days()) - DAYS_FROM_1900),
        clock(minutes * 60, 0)
    )
}

/// `count` units of 10^-scale seconds since midnight.
fn clock(count: u128, scale: u8) -> String {
    let per_second = 10_u128.pow(u32::from(scale));
    let seconds = count / per_second;
    let fraction = count % per_second;
    let text = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    );
    if scale == 0 {
        text
    } else {
        format!("{text}.{fraction:0width$}", width = usize::from(scale))
    }
}

/// `yyyy-mm-dd` of a day counted from 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn day(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// A value in text, for a column whose values are of more than one type.
fn text(value: Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => if b { "1" } else { "0" }.to_owned(),
        Value::Int(n) => n.to_string(),
        Value::UInt(n) => n.to_string(),
        Value::Float32(n) => n.to_string(),
        Value::Float64(n) => n.to_string(),
        Value::Bytes(bytes) => hex(&bytes),
        Value::Decimal(text)
        | Value::Text(text)
        | Value::Date(text)
        | Value::Time(text)
        | Value::Timestamp(text)
        | Value::TimestampTz(text)
        | Value::Uuid(text)
        | Value::Json(text) => text,
        Value::Array(_) => String::new(),
        Value::Other(other) => other.text,
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(2 + bytes.len() * 2);
    text.push_str("0x");
    for byte in bytes {
        text.push_str(&format!("{byte:02X}"));
    }
    text
}

fn other(type_name: &str, text: String) -> Value {
    Value::Other(Box::new(OtherValue {
        type_name: type_name.to_owned(),
        text,
    }))
}

#[cfg(test)]
mod tests {
    use tiberius::VarLenContext;

    use super::*;

    fn sized_type(ty: VarLenType, len: usize) -> String {
        type_name(&TypeInfo::VarLenSized(VarLenContext::new(ty, len, None)))
    }

    #[test]
    fn type_names_as_sql_server_writes_them() {
        assert_eq!(type_name(&TypeInfo::FixedLen(FixedLenType::Int4)), "int");
        assert_eq!(
            type_name(&TypeInfo::FixedLen(FixedLenType::Money4)),
            "smallmoney"
        );
        assert_eq!(sized_type(VarLenType::Intn, 8), "bigint");
        assert_eq!(sized_type(VarLenType::Intn, 1), "tinyint");
        assert_eq!(sized_type(VarLenType::Floatn, 4), "real");
        assert_eq!(sized_type(VarLenType::Floatn, 8), "float");
        assert_eq!(sized_type(VarLenType::Datetimen, 4), "smalldatetime");
        assert_eq!(sized_type(VarLenType::Datetime2, 7), "datetime2(7)");
        assert_eq!(sized_type(VarLenType::Timen, 0), "time(0)");
        assert_eq!(sized_type(VarLenType::NVarchar, 100), "nvarchar(50)");
        assert_eq!(sized_type(VarLenType::NVarchar, MAX), "nvarchar(max)");
        assert_eq!(sized_type(VarLenType::NChar, 20), "nchar(10)");
        assert_eq!(sized_type(VarLenType::BigVarChar, MAX), "varchar(max)");
        assert_eq!(sized_type(VarLenType::BigVarBin, 16), "varbinary(16)");
        assert_eq!(sized_type(VarLenType::SSVariant, 8016), "sql_variant");
        let decimal = TypeInfo::VarLenSizedPrecision {
            ty: VarLenType::Decimaln,
            size: 9,
            precision: 10,
            scale: 2,
        };
        assert_eq!(type_name(&decimal), "decimal(10,2)");
    }

    #[test]
    fn decimals_keep_every_digit() {
        let n = |value: i128, scale: u8| decimal(Numeric::new_with_scale(value, scale));
        assert_eq!(n(35_000, 4), "3.5000");
        assert_eq!(n(-5, 4), "-0.0005");
        assert_eq!(n(-12, 0), "-12");
        assert_eq!(n(0, 2), "0.00");
        assert_eq!(
            n(99_999_999_999_999_999_999_999_999_999_999_999_999, 38),
            "0.99999999999999999999999999999999999999"
        );
        assert_eq!(
            n(-99_999_999_999_999_999_999_999_999_999_999_999_999, 0),
            "-99999999999999999999999999999999999999"
        );
    }

    #[test]
    fn days_from_both_epochs() {
        assert_eq!(date(Date::new(0)), "0001-01-01");
        assert_eq!(date(Date::new(3_652_058)), "9999-12-31");
        assert_eq!(date(Date::new(719_162)), "1970-01-01");
        assert_eq!(date(Date::new(738_885)), "2024-01-01");
        assert_eq!(date(Date::new(738_944)), "2024-02-29");
        assert_eq!(day(-DAYS_FROM_1900), "1900-01-01");
        assert_eq!(day(-DAYS_FROM_1900 - 53_690), "1753-01-01");
    }

    #[test]
    fn datetime_ticks_round_as_the_server_does() {
        let at = |fragments: u32| datetime(DateTime::new(0, fragments));
        assert_eq!(at(0), "1900-01-01 00:00:00.000");
        assert_eq!(at(1), "1900-01-01 00:00:00.003");
        assert_eq!(at(2), "1900-01-01 00:00:00.007");
        assert_eq!(at(3), "1900-01-01 00:00:00.010");
        assert_eq!(at(300 * 86_400 - 1), "1900-01-01 23:59:59.997");
        assert_eq!(
            datetime(DateTime::new(-53_690, 0)),
            "1753-01-01 00:00:00.000"
        );
        assert_eq!(
            smalldatetime(SmallDateTime::new(45_290, 1_439)),
            "2024-01-01 23:59:00"
        );
    }

    #[test]
    fn times_keep_their_scale() {
        assert_eq!(time(Time::new(0, 0)), "00:00:00");
        assert_eq!(time(Time::new(863_999_999_999, 7)), "23:59:59.9999999");
        assert_eq!(time(Time::new(45_296_120, 3)), "12:34:56.120");
        let moment = DateTime2::new(Date::new(738_885), Time::new(452_961_234_567, 7));
        assert_eq!(datetime2(moment), "2024-01-01 12:34:56.1234567");
    }

    #[test]
    fn offsets_turn_utc_into_local_time() {
        let utc = |days: u32, seconds: u64| DateTime2::new(Date::new(days), Time::new(seconds, 0));
        assert_eq!(
            datetimeoffset(DateTimeOffset::new(utc(738_885, 3_600), 420)),
            "2024-01-01 08:00:00 +07:00"
        );
        assert_eq!(
            datetimeoffset(DateTimeOffset::new(utc(738_885, 3_600), -330)),
            "2023-12-31 19:30:00 -05:30"
        );
        assert_eq!(
            datetimeoffset(DateTimeOffset::new(utc(738_885, 0), 0)),
            "2024-01-01 00:00:00 +00:00"
        );
    }

    #[test]
    fn variants_and_clr_types_are_other() {
        assert_eq!(
            Decoder::Variant.decode(ColumnData::I32(Some(7))),
            other("sql_variant", "7".to_owned())
        );
        assert_eq!(Decoder::Variant.decode(ColumnData::I32(None)), Value::Null);
        assert_eq!(
            Decoder::Udt("hierarchyid".into()).decode(ColumnData::Binary(Some(vec![0x58].into()))),
            other("hierarchyid", "0x58".to_owned())
        );
        assert_eq!(
            Decoder::Plain.decode(ColumnData::Binary(Some(vec![0xab].into()))),
            Value::Bytes(vec![0xab])
        );
    }
}
