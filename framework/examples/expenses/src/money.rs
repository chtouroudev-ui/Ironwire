//! What is calculated, without a database: amounts are whole numbers of the smallest unit of a
//! currency, such as cents, and never a `f64`.

/// The largest amount of one expense. Sums of millions of them fit an `i64`.
pub const MOST: i64 = 1_000_000_000_000;

/// The most parts that one person can have of an expense.
pub const MOST_PARTS: u32 = 100;

#[derive(Debug, PartialEq, Eq)]
pub struct Currency {
    pub code: &'static str,
    /// How many digits there are after the point.
    pub digits: usize,
}

/// Those that a group can have, with the digits of ISO 4217.
pub const CURRENCIES: [Currency; 9] = [
    Currency { code: "EUR", digits: 2 },
    Currency { code: "USD", digits: 2 },
    Currency { code: "GBP", digits: 2 },
    Currency { code: "CHF", digits: 2 },
    Currency { code: "CAD", digits: 2 },
    Currency { code: "AED", digits: 2 },
    Currency { code: "MAD", digits: 2 },
    Currency { code: "TND", digits: 3 },
    Currency { code: "JPY", digits: 0 },
];

impl Currency {
    pub fn find(code: &str) -> Option<&'static Currency> {
        CURRENCIES.iter().find(|it| it.code == code)
    }

    /// Reads what somebody typed, such as `12`, `12.5` or `12,50`. `None` if it is not an amount above
    /// nothing, is above `MOST`, or has more digits than the currency: it is never rounded.
    pub fn read(&self, text: &str) -> Option<i64> {
        let text = text.trim();
        let (whole, part) = text.split_once(['.', ',']).unwrap_or((text, ""));
        let digits = |it: &str| it.bytes().all(|it| it.is_ascii_digit());
        if whole.is_empty() || whole.len() > 15 || part.len() > self.digits || !digits(whole) || !digits(part) {
            return None;
        }
        // `12.5` is 1250 cents: the digits that are missing are zeros.
        let amount = format!("{whole}{part:0<width$}", width = self.digits).parse::<i64>().ok()?;
        (1..=MOST).contains(&amount).then_some(amount)
    }

    /// `12.50 EUR`, and `-0.05 EUR`. It takes a reference, since templates give one.
    pub fn show(&self, amount: &i64) -> String {
        let amount = *amount;
        let sign = if amount < 0 { "-" } else { "" };
        let unit = 10u64.pow(self.digits as u32);
        let (whole, part) = (amount.unsigned_abs() / unit, amount.unsigned_abs() % unit);
        match self.digits {
            0 => format!("{sign}{whole} {}", self.code),
            digits => format!("{sign}{whole}.{part:0digits$} {}", self.code),
        }
    }
}

/// Divides `amount` by the parts that each one has, such as 1 for each, or 2 for a couple. The sum is
/// always `amount`, and nobody is a whole cent away from their exact share. Who gets one of the cents that
/// are left over begins at `turn`, so that it is not always the same person.
///
/// Empty if nobody has a part.
pub fn split(amount: i64, parts: &[u32], turn: usize) -> Vec<i64> {
    let total: i128 = parts.iter().map(|it| i128::from(*it)).sum();
    if total == 0 {
        return Vec::new();
    }
    let exact = |parts: u32| i128::from(amount) * i128::from(parts);
    let mut shares: Vec<i64> = parts.iter().map(|it| (exact(*it) / total) as i64).collect();
    let mut left = amount - shares.iter().sum::<i64>();
    for i in (0..parts.len()).map(|i| (i + turn % parts.len()) % parts.len()) {
        // Only who has less than their exact share. There are always enough of them: what is left is the
        // sum of what they lack, and each lacks less than one.
        if left > 0 && exact(parts[i]) % total != 0 {
            shares[i] += 1;
            left -= 1;
        }
    }
    shares
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transfer {
    pub from: i64,
    pub to: i64,
    pub amount: i64,
}

/// Who pays whom so that all are even. `balances` has each person once, with what they are owed (above
/// zero) or owe (below), and its sum is zero. There are fewer payments than people. That is not always the least
/// possible, which is a hard problem and rarely differs in a small group.
pub fn settle(balances: &[(i64, i64)]) -> Vec<Transfer> {
    let mut open: Vec<(i64, i64)> = balances.to_vec();
    let mut transfers = Vec::new();
    loop {
        // The lower number first if two are equal, so that all see the same list.
        let to = open.iter().enumerate().filter(|it| it.1.1 > 0).max_by_key(|it| (it.1.1, -it.1.0));
        let from = open.iter().enumerate().filter(|it| it.1.1 < 0).min_by_key(|it| (it.1.1, it.1.0));
        let (Some((from, _)), Some((to, _))) = (from, to) else { return transfers };
        let amount = open[to].1.min(-open[from].1);
        open[from].1 += amount;
        open[to].1 -= amount;
        transfers.push(Transfer { from: open[from].0, to: open[to].0, amount });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Numbers that look random and are the same each time.
    struct Numbers(u64);

    impl Numbers {
        fn below(&mut self, end: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % end
        }
    }

    #[test]
    fn amounts() {
        let [eur, tnd, jpy] = ["EUR", "TND", "JPY"].map(|it| Currency::find(it).unwrap());
        for (text, amount) in [("12", 1200), ("12.5", 1250), (" 12,50 ", 1250), ("0.01", 1), ("007", 700), ("3.", 300)]
        {
            assert_eq!(eur.read(text), Some(amount), "{text}");
        }
        for text in [
            "",
            "0",
            "0.00",
            "-1",
            "+1",
            "1.234",
            "1,000.00",
            "1e3",
            ".5",
            "1 000",
            "٣",
            "99999999999999999999",
            "10000000000.01",
        ] {
            assert_eq!(eur.read(text), None, "{text}");
        }
        assert_eq!(
            (eur.read("10000000000"), tnd.read("1.5"), jpy.read("150"), jpy.read("1.5")),
            (Some(MOST), Some(1500), Some(150), None)
        );
        assert_eq!(
            [eur.show(&1205), eur.show(&-5), tnd.show(&1500), jpy.show(&150)],
            ["12.05 EUR", "-0.05 EUR", "1.500 TND", "150 JPY"]
        );
        assert_eq!(eur.show(&i64::MIN), "-92233720368547758.08 EUR");
    }

    #[test]
    fn a_cent_that_is_left_over() {
        assert_eq!(split(1000, &[1, 1, 1], 0), [334, 333, 333]);
        assert_eq!(split(1000, &[1, 1, 1], 1), [333, 334, 333]);
        assert_eq!(split(1000, &[1, 1, 1], 5), [333, 333, 334]);
        assert_eq!(split(1000, &[2, 0, 1], 1), [666, 0, 334]);
        assert_eq!(split(1, &[1, 1], 0), [1, 0]);
        assert!(split(1000, &[0, 0], 0).is_empty() && split(1000, &[], 3).is_empty());
    }

    #[test]
    fn nothing_is_lost() {
        let mut numbers = Numbers(7);
        for _ in 0..50_000 {
            let most = [100, MOST as u64][numbers.below(2) as usize];
            let amount = 1 + numbers.below(most) as i64;
            let count = 1 + numbers.below(12);
            let mut parts: Vec<u32> = (0..count).map(|_| numbers.below(4) as u32).collect();
            parts[0] += 1;
            let shares = split(amount, &parts, numbers.below(100) as usize);
            assert_eq!(shares.iter().sum::<i64>(), amount);
            let total: i128 = parts.iter().map(|it| i128::from(*it)).sum();
            for (share, parts) in shares.iter().zip(&parts) {
                let off = i128::from(*share) * total - i128::from(amount) * i128::from(*parts);
                assert!(*share >= 0 && off.abs() < total, "{amount} {parts:?} {shares:?}");
            }
        }
    }

    #[test]
    fn all_are_even_afterwards() {
        let mut numbers = Numbers(11);
        for _ in 0..20_000 {
            let count = 1 + numbers.below(12) as i64;
            let mut balances: Vec<(i64, i64)> = (0..count).map(|id| (id, numbers.below(2001) as i64 - 1000)).collect();
            balances[0].1 -= balances.iter().map(|it| it.1).sum::<i64>();
            let transfers = settle(&balances);
            assert!(transfers.len() < count as usize, "{balances:?} {transfers:?}");
            for it in &transfers {
                assert!(it.amount > 0 && it.from != it.to);
                balances[it.from as usize].1 += it.amount;
                balances[it.to as usize].1 -= it.amount;
            }
            assert!(balances.iter().all(|it| it.1 == 0));
        }
        let one = Transfer { from: 2, to: 1, amount: 500 };
        assert_eq!(settle(&[(1, 800), (2, -500), (3, -300)]), [one, Transfer { from: 3, to: 1, amount: 300 }]);
    }
}
