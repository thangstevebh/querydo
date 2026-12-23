/// Bytes as Finder writes them: 1 KB is 1,000 bytes; one decimal below 100 of a unit, none from
/// 100; KB below 0.1 MB, rounded up so a file with bytes is never `0 KB`, as Import writes it.
/// `13 KB`, `85.2 MB`, `742 MB`, `1.2 GB`.
pub fn file_size(bytes: u64) -> String {
    if bytes < 100_000 {
        return format!("{} KB", bytes.div_ceil(1_000));
    }
    let (unit, name) = if bytes < 999_500_000 {
        (1_000_000, "MB")
    } else {
        (1_000_000_000, "GB")
    };
    let tenths = (bytes * 10 + unit / 2) / unit;
    if tenths >= 1_000 {
        format!("{} {name}", (bytes + unit / 2) / unit)
    } else {
        format!("{}.{} {name}", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_written_as_finder_writes_them() {
        let cases = [
            (0, "0 KB"),
            (1, "1 KB"),
            (1_000, "1 KB"),
            (1_001, "2 KB"),
            (12_400, "13 KB"),
            (99_000, "99 KB"),
            (100_000, "0.1 MB"),
            (412_300, "0.4 MB"),
            (85_210_000, "85.2 MB"),
            (99_949_999, "99.9 MB"),
            (99_950_000, "100 MB"),
            (742_400_000, "742 MB"),
            (999_499_999, "999 MB"),
            (999_500_000, "1.0 GB"),
            (1_200_000_000, "1.2 GB"),
            (1_250_000_000, "1.3 GB"),
            (142_600_000_000, "143 GB"),
        ];
        for (bytes, text) in cases {
            assert_eq!(file_size(bytes), text, "{bytes}");
        }
    }
}
