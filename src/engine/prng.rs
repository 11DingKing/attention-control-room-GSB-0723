#[derive(Debug, Clone)]
pub struct DeterministicPrng {
    state: [u64; 4],
}

impl DeterministicPrng {
    pub fn new(seed: u64) -> Self {
        let mut state = [0u64; 4];
        let mut s = seed;
        for i in 0..4 {
            s = s.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = s;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z = z ^ (z >> 31);
            state[i] = z;
        }
        let mut prng = Self { state };
        for _ in 0..20 {
            prng.next_u64();
        }
        prng
    }

    fn rotl(x: u64, k: u64) -> u64 {
        (x << k) | (x >> (64 - k))
    }

    pub fn next_u64(&mut self) -> u64 {
        let result = Self::rotl(self.state[1].wrapping_mul(5), 7).wrapping_mul(9);
        let t = self.state[1] << 17;

        self.state[2] ^= self.state[0];
        self.state[3] ^= self.state[1];
        self.state[1] ^= self.state[2];
        self.state[0] ^= self.state[3];

        self.state[2] ^= t;
        self.state[3] = Self::rotl(self.state[3], 45);

        result
    }

    pub fn next_u32(&mut self) -> u32 {
        self.next_u64() as u32
    }

    pub fn next_range(&mut self, min: u64, max: u64) -> u64 {
        if min >= max {
            return min;
        }
        let range = max - min;
        min + (self.next_u64() % range)
    }

    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn next_bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }

    pub fn choose<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let idx = self.next_range(0, items.len() as u64) as usize;
        &items[idx]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_determinism() {
        let mut a = DeterministicPrng::new(42);
        let mut b = DeterministicPrng::new(42);
        for _ in 0..1000 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }

    #[test]
    fn test_different_seeds() {
        let mut a = DeterministicPrng::new(1);
        let mut b = DeterministicPrng::new(2);
        let mut any_different = false;
        for _ in 0..100 {
            if a.next_u64() != b.next_u64() {
                any_different = true;
                break;
            }
        }
        assert!(any_different);
    }

    #[test]
    fn test_range() {
        let mut prng = DeterministicPrng::new(12345);
        for _ in 0..1000 {
            let v = prng.next_range(10, 20);
            assert!(v >= 10 && v < 20);
        }
    }
}
