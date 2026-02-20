use std::arch::x86_64::{
    self, __m256i, _mm256_cmpeq_epi8, _mm256_cvtps_epi32, _mm256_extract_epi32, _mm256_loadu_si256,
    _mm256_movemask_epi8, _mm256_or_si256, _mm256_set1_epi8, _mm256_setzero_si256,
};

pub fn find_char_class<'a, const N: usize, const OUT: usize>(
    data: &[u8],
    class: [char; N],
    out: &'a mut [usize; OUT],
) -> &'a mut [usize] {
    let mut classvs: [__m256i; N] = unsafe { [_mm256_setzero_si256(); N] };
    for i in 0..N {
        classvs[i] = unsafe { _mm256_set1_epi8(class[i] as i8) };
    }

    let mut count = 0;
    //for i in (0..data.len()).step_by(32) {
    let bits = unsafe {
        let ptr = data.as_ptr(); //.add(i);
        let chunkv = _mm256_loadu_si256(ptr as *const __m256i);
        let mut mask_acc = _mm256_setzero_si256();
        for classv in classvs.iter() {
            let mask = _mm256_cmpeq_epi8(chunkv, *classv);
            mask_acc = _mm256_or_si256(mask_acc, mask);
        }
        _mm256_movemask_epi8(mask_acc) as u32
    };
    let mut m = bits;
    while m != 0 {
        let idx = m.trailing_zeros() as usize;
        out[count] = idx;
        m &= m - 1;
        count += 1;
    }
    //}

    &mut out[..count]
}

#[cfg(test)]
mod tests {
    use crate::strings::find_char_class;

    #[test]
    fn test_single_character() {
        let classes = [' '];

        let st = " 123456789 123456789 123456789  ".as_bytes();

        let mut out = [0; 32];

        let slice_out = find_char_class(st, classes, &mut out);

        assert_eq!(slice_out.len(), 5);
        assert_eq!(slice_out, [0, 10, 20, 30, 31]);
    }

    #[test]
    fn test_multi_character() {
        let classes = [' ', '\n'];

        let st = " \n12345678\n123456789\n123456789 \n".as_bytes();

        let mut out = [0; 32];

        let slice_out = find_char_class(st, classes, &mut out);

        assert_eq!(slice_out.len(), 6);
        assert_eq!(slice_out, [0, 1, 10, 20, 30, 31]);
    }

    #[test]
    fn test_under_32() {
        let classes = [' '];

        let st = " 123456".as_bytes();

        let mut out = [0; 32];

        let slice_out = find_char_class(st, classes, &mut out);

        println!("{:?}", slice_out);
    }
}
