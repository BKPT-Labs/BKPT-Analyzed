// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared finite-sample statistics for stored and visible signal windows.

/// Equal-width bin for finite observations. Scaling is needed only when the
/// range subtraction overflows; constant signals occupy the first bin.
pub fn histogram_bin(value: f64, min: f64, max: f64, bins: usize) -> usize {
    if bins <= 1 || max <= min { return 0; }
    let width = max - min;
    let fraction = if width.is_finite() { (value - min) / width } else {
        let scale = min.abs().max(max.abs());
        (value / scale - min / scale) / (max / scale - min / scale)
    };
    ((fraction * bins as f64) as usize).min(bins - 1)
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Moments {
    pub count: u64,
    pub mean: f64,
    pub min: f64,
    pub max: f64,
    pub last: f64,
    scale: f64,
    squares: f64,
    m2: f64,
}

impl Moments {
    /// Exact continuation state, including signed zeros. Storage adapters use
    /// integer words instead of passing private accumulators through JSON f64.
    pub fn save_bits(&self)->[u64;8]{[self.count,self.mean.to_bits(),self.min.to_bits(),
        self.max.to_bits(),self.last.to_bits(),self.scale.to_bits(),self.squares.to_bits(),self.m2.to_bits()]}
    pub fn restore_bits(words:[u64;8])->Result<Self,String>{
        let values=words[1..].iter().map(|&bits|f64::from_bits(bits)).collect::<Vec<_>>();
        if values.iter().any(|v|!v.is_finite())||values[4]<0.0||values[5]<0.0
            ||(words[0]>0&&(values[1]>values[2]||values[4]<values[1].abs().max(values[2].abs()))) {
            return Err("Invalid saved numeric moments".into());
        }
        Ok(Self{count:words[0],mean:values[0],min:values[1],max:values[2],last:values[3],
            scale:values[4],squares:values[5],m2:values[6]})
    }
    /// Merge consecutive groups without changing sample weights. Scaled
    /// squares keep finite extreme values representable just as `push` does.
    pub fn merge(&mut self, other: &Self) {
        if other.count == 0 { return; }
        if self.count == 0 { *self = other.clone(); return; }
        let count = self.count + other.count;
        let scale = self.scale.max(other.scale);
        let wa = self.count as f64 / count as f64;
        let wb = other.count as f64 / count as f64;
        let delta = other.mean - self.mean;
        let mean = if delta.is_finite() { self.mean + delta * wb }
            else { self.mean * wa + other.mean * wb };
        let (ra, rb, d) = if scale > 0.0 {
            (self.scale / scale, other.scale / scale,
                if delta.is_finite() { delta / scale } else { other.mean / scale - self.mean / scale })
        } else { (0.0, 0.0, 0.0) };
        self.m2 = self.m2 * ra * ra + other.m2 * rb * rb
            + d * d * (self.count as f64 * wb);
        self.squares = self.squares * ra * ra + other.squares * rb * rb;
        self.scale = scale;
        self.count = count;
        self.mean = mean;
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
        self.last = other.last;
    }
    /// Non-finite readings are gaps, not numeric observations.
    pub fn push(&mut self, value: f64) -> bool {
        if !value.is_finite() { return false; }
        let magnitude = value.abs();
        if magnitude > self.scale {
            let ratio = self.scale / magnitude;
            self.squares *= ratio * ratio;
            self.m2 *= ratio * ratio;
            self.scale = magnitude;
        }
        self.count += 1;
        if self.count == 1 {
            self.mean = value;
            self.min = value;
            self.max = value;
        } else {
            let old_mean = self.mean;
            let delta = value - old_mean;
            let n = self.count as f64;
            // Keep subtraction in original units for small variation around
            // a large baseline. Opposite extreme values need a weighted mean
            // because their subtraction can overflow even when the mean fits.
            self.mean = if delta.is_finite() { old_mean + delta / n }
                else { old_mean * (1.0 - 1.0 / n) + value / n };
            if self.scale > 0.0 {
                let d1 = if delta.is_finite() { delta / self.scale }
                    else { value / self.scale - old_mean / self.scale };
                let delta2 = value - self.mean;
                let d2 = if delta2.is_finite() { delta2 / self.scale }
                    else { value / self.scale - self.mean / self.scale };
                self.m2 += d1 * d2;
            }
            self.min = self.min.min(value);
            self.max = self.max.max(value);
        }
        if self.scale > 0.0 { self.squares += (value / self.scale).powi(2); }
        self.last = value;
        true
    }

    pub fn rms(&self) -> f64 {
        if self.count == 0 { return f64::NAN; }
        self.scale * (self.squares / self.count as f64).clamp(0.0, 1.0).sqrt()
    }

    pub fn std_dev(&self) -> f64 {
        if self.count == 0 { return f64::NAN; }
        self.scale * (self.m2 / self.count as f64).clamp(0.0, 1.0).sqrt()
    }

    /// Chart order: last, minimum, maximum, mean, RMS.
    pub fn statistics(&self) -> [f64; 5] {
        if self.count == 0 { [f64::NAN; 5] }
        else { [self.last, self.min, self.max, self.mean, self.rms()] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_moments_preserve_weights_and_extreme_values() {
        for values in [vec![1e12,1e12+1.,1e12+2.,1e12+3.],vec![f64::MAX,-f64::MAX,f64::MAX,-f64::MAX],vec![0.;1001]] {
            let mut eager=Moments::default();for &v in &values{eager.push(v);}
            for width in [1,2,3,64] {
                let mut merged=Moments::default();
                for chunk in values.chunks(width){let mut part=Moments::default();for &v in chunk{part.push(v);}merged.merge(&part);}
                assert_eq!(merged.count,eager.count);
                for (a,b) in merged.statistics().into_iter().chain([merged.std_dev()]).zip(eager.statistics().into_iter().chain([eager.std_dev()])) {
                    let scale=values.iter().copied().map(f64::abs).fold(1.,f64::max);
                    assert!((a-b).abs()<=1e-12*scale,"{width}: {a} != {b}");
                }
            }
        }
    }

    #[test]
    fn histogram_preserves_tiny_ranges_and_extreme_values() {
        assert_eq!(histogram_bin(1e-20, 1e-20, 2e-20, 10), 0);
        assert_eq!(histogram_bin(2e-20, 1e-20, 2e-20, 10), 9);
        assert_eq!(histogram_bin(f64::MAX, f64::MAX, f64::MAX, 10), 0);
        assert_eq!(histogram_bin(0.0, -f64::MAX, f64::MAX, 10), 5);
        assert_eq!(histogram_bin(f64::MAX, -f64::MAX, f64::MAX, 10), 9);
    }

    #[test]
    fn finite_extremes_and_small_variation_preserve_population_moments() {
        for scale in [1e200, f64::MAX] {
            let mut m = Moments::default(); m.push(scale); m.push(-scale);
            assert_eq!(m.mean, 0.0);
            assert_eq!(m.rms(), scale);
            assert_eq!(m.std_dev(), scale);
        }
        let mut m = Moments::default();
        for value in [1e12, 1e12 + 1.0, f64::NAN, 1e12 + 2.0, f64::INFINITY] { m.push(value); }
        assert_eq!(m.count, 3);
        assert_eq!(m.mean, 1e12 + 1.0);
        assert!((m.std_dev() - (2.0f64 / 3.0).sqrt()).abs() < 1e-12);
        let mut zero = Moments::default(); zero.push(0.0); zero.push(0.0);
        assert_eq!(zero.statistics(), [0.0; 5]);
        assert_eq!(zero.std_dev(), 0.0);
        assert!(Moments::default().statistics().iter().all(|v| v.is_nan()));
    }
}
