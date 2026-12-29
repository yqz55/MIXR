//! Bytewise Cauchy Reed-Solomon redundancy for the GameStream layout.
//! Original coefficient convention from nanors (see third party notices).
use std::sync::OnceLock;

pub const fn parity(n: usize) -> usize {
    n.div_ceil(5)
}

struct Field {
    products: Vec<[u8; 256]>,
    inverse: [u8; 256],
}
impl Field {
    fn get() -> &'static Self {
        static FIELD: OnceLock<Field> = OnceLock::new();
        FIELD.get_or_init(|| {
            let mut products = vec![[0; 256]; 256];
            let mut inverse = [0; 256];
            for a in 1..256 {
                for b in 1..256 {
                    let mut p = 0u8;
                    let mut f = a as u8;
                    for bit in 0..8 {
                        if (1 << bit) & b != 0 {
                            p ^= f;
                        }
                        f = if f & 128 != 0 {
                            (f << 1) ^ 0x1d
                        } else {
                            f << 1
                        };
                    }
                    products[a][b] = p;
                    if p == 1 {
                        inverse[a] = b as u8;
                    }
                }
            }
            Self { products, inverse }
        })
    }

    fn add(&self, to: &mut [u8], from: &[u8], factor: u8) {
        if factor == 0 {
            return;
        }
        let table = &self.products[factor as usize];
        for (out, &value) in to.iter_mut().zip(from) {
            *out ^= table[value as usize];
        }
    }
    fn scale(&self, dst: &mut [u8], factor: u8) {
        let table = &self.products[factor as usize];
        for slot in dst {
            *slot = table[*slot as usize];
        }
    }
}

pub fn encode<const N: usize>(source: &[[u8; N]]) -> Vec<[u8; N]> {
    let field = Field::get();
    let n = parity(source.len());
    let mut output = vec![[0u8; N]; n];
    for (j, row) in output.iter_mut().enumerate() {
        for (i, bytes) in source.iter().enumerate() {
            field.add(row, bytes, field.inverse[(n + i) ^ j]);
        }
    }
    output
}

/// Solve only the missing rows. Receiving all data rows is the fast path.
pub fn recover<const N: usize>(rows: &mut [Option<Box<[u8; N]>>], count: usize) -> bool {
    let missing: Vec<_> = (0..count).filter(|&i| rows[i].is_none()).collect();
    if missing.is_empty() {
        return true;
    }
    let available: Vec<_> = (count..rows.len())
        .filter(|&i| rows[i].is_some())
        .take(missing.len())
        .collect();
    if available.len() != missing.len() {
        return false;
    }
    let field = Field::get();
    let n = parity(count);
    let mut equations = Vec::with_capacity(missing.len());
    for &idx in &available {
        let j = idx - count;
        let coeff = |i: usize| field.inverse[(n + i) ^ j];
        let mut value = rows[idx].take().unwrap();
        for (i, row) in rows[..count].iter().enumerate() {
            if let Some(bytes) = row {
                field.add(value.as_mut_slice(), bytes.as_slice(), coeff(i));
            }
        }
        let matrix = missing.iter().map(|&i| coeff(i)).collect::<Vec<_>>();
        equations.push((matrix, value));
    }
    for pos in 0..equations.len() {
        let (left, remaining) = equations.split_at_mut(pos);
        let ((pivot, payload), right) = remaining.split_first_mut().unwrap();
        let factor = field.inverse[pivot[pos] as usize];
        if factor == 0 {
            return false;
        }
        field.scale(pivot, factor);
        field.scale(payload.as_mut_slice(), factor);
        for (row, value) in left.iter_mut().chain(right) {
            let multiplier = row[pos];
            field.add(row, pivot, multiplier);
            field.add(value.as_mut_slice(), payload.as_slice(), multiplier);
        }
    }
    for (i, (_, bytes)) in missing.into_iter().zip(equations) {
        rows[i] = Some(bytes);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn game_matrix_and_erasures() {
        assert_eq!(
            Field::get().inverse[..8],
            [0, 1, 142, 244, 71, 167, 122, 186]
        );
        for n in [1, 2, 5, 6, 16, 55, 199, 200] {
            let raw = (0..n).map(|i| [i as u8; 31]).collect::<Vec<_>>();
            let mut shards = raw
                .iter()
                .copied()
                .chain(encode(&raw))
                .map(|r| Some(Box::new(r)))
                .collect::<Vec<_>>();
            for i in (0..shards.len()).step_by(6) {
                shards[i] = None;
            }
            assert!(recover(&mut shards, n));
            for (expected, actual) in raw.iter().zip(&shards) {
                assert_eq!(Some(expected), actual.as_deref());
            }
        }
    }
}
