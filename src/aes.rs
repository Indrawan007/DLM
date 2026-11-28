//! AES-128-CBC tulisan sendiri — membuka segmen HLS `#EXT-X-KEY:METHOD=AES-128`.
//!
//! AES-128 adalah satu-satunya metode enkripsi HLS yang kuncinya boleh diminta
//! siapa saja: URI-nya tertulis di playlist, tanpa DRM dan tanpa server lisensi.
//! Menolak stream semacam itu berarti menyuruh user mencari alat lain untuk
//! sesuatu yang sebenarnya sudah bisa dikerjakan di sini.
//!
//! Kenapa ditulis tangan, bukan dependensi atau proses anak:
//!
//! - **Bukan crate.** CI membangun dengan `--locked`, jadi menambah `aes`/`cbc`
//!   berarti mengubah `Cargo.lock` dan menarik kode pihak ketiga untuk dua ratus
//!   baris yang standarnya terbuka, tidak berubah sejak 2001, dan punya vektor
//!   uji terbitan.
//! - **Bukan proses anak.** Menyisipkan `openssl` atau `ffmpeg` di jalur ini
//!   mengembalikan persis dua hal yang dihindari seluruh desain unduh stream:
//!   dependensi runtime, dan rahasia (URL kunci, cookie) yang terbaca semua user
//!   lokal lewat `/proc/<pid>/cmdline`.
//!
//! Yang diimplementasikan adalah **arah dekripsi** (`InvCipher`, FIPS-197 §5.3)
//! karena memang itu yang dibutuhkan CBC:
//!
//! ```text
//! plaintext[i] = D(ciphertext[i]) XOR ciphertext[i-1]
//! ```
//!
//! Arah enkripsi tidak dipakai produksi sama sekali. Ia tetap ada di berkas ini,
//! di bawah `#[cfg(test)]`, sebagai pasangan round-trip: `decrypt(encrypt(x)) == x`
//! menangkap kesalahan yang tidak terlihat dari vektor terbitan saja (misalnya
//! dua langkah yang keliru dengan cara yang saling meniadakan).
//!
//! Tabel-tabelnya dihitung saat kompilasi dari definisinya, bukan disalin sebagai
//! deretan angka: S-box dari invers di GF(2⁸) + transformasi affine, `RCON` dari
//! `xtime` berulang, dan tabel pengali InvMixColumns dari perkalian GF(2⁸).
//! Tabel salinan hanya bisa diperiksa dengan membandingkannya ke tabel lain;
//! tabel yang dihitung bisa diuji terhadap sifat yang wajib dimilikinya.
//!
//! Soal kecepatan: tidak ada AES-NI di sini, jadi ia lebih lambat daripada
//! implementasi yang memakai instruksi CPU itu. Yang membuat itu tidak masalah
//! adalah bentuk pekerjaannya — segmen HLS datang lewat jaringan, beberapa ratus
//! kilobyte sampai beberapa megabyte, dan dekripsinya berjalan sambil byte-nya
//! tiba, bukan sesudah seluruh segmen terkumpul di memori.
//!
//! Angka di dalam tes modul ini adalah vektor terbitan FIPS-197 dan SP 800-38A,
//! plus ciphertext yang dibuat implementasi AES lain yang berdiri sendiri. Bukan
//! keluaran kode ini sendiri, supaya tesnya tidak bisa lulus dengan cara
//! menyetujui kesalahannya sendiri.

use anyhow::{bail, Result};

/// Panjang kunci AES-128, dalam byte.
pub const KEY_SIZE: usize = 16;

/// Panjang satu blok AES, dalam byte — juga panjang IV.
pub const BLOCK_SIZE: usize = 16;

/// Jumlah putaran AES-128 (FIPS-197 §5.1: `Nr = 10` untuk kunci 128 bit).
const ROUNDS: usize = 10;

/// Jumlah word hasil `KeyExpansion`: empat word per putaran, plus satu putaran.
const WORDS: usize = 4 * (ROUNDS + 1);

/// S-box AES (SubBytes).
const SBOX: [u8; 256] = build_sbox();

/// Kebalikan S-box (InvSubBytes). Dibangun dari `SBOX`, jadi keduanya tidak
/// mungkin melenceng satu sama lain.
const INV_SBOX: [u8; 256] = build_inv_sbox();

/// `RCON[i]`: konstanta putaran, `xtime` yang diulang dari 1.
const RCON: [u8; ROUNDS] = build_rcon();

/// Tabel pengali InvMixColumns. Perkalian dengan 9, 11, 13, dan 14 terjadi 16
/// kali per blok; menyimpan hasilnya membuat InvMixColumns jadi 16 pembacaan
/// tabel, bukan puluhan shift-and-xor.
const MUL9: [u8; 256] = build_mul_table(9);
const MUL11: [u8; 256] = build_mul_table(11);
const MUL13: [u8; 256] = build_mul_table(13);
const MUL14: [u8; 256] = build_mul_table(14);

/// `xtime`: kalikan dengan 2 di GF(2⁸), polinomial reduksi `x⁸+x⁴+x³+x+1`.
///
/// Perhitungannya memakai `u16` supaya bit yang bergeser keluar tetap terlihat;
/// bit itulah yang menentukan apakah reduksi perlu dilakukan.
const fn xtime(value: u8) -> u8 {
    let doubled = (value as u16) << 1;
    let reduced = if (doubled & 0x100) != 0 {
        doubled ^ 0x1B
    } else {
        doubled
    };
    reduced as u8
}

/// Perkalian dua elemen GF(2⁸). Hanya dipakai untuk membangun tabel saat
/// kompilasi, jadi kecepatannya tidak berpengaruh pada apa pun.
const fn gmul(left: u8, right: u8) -> u8 {
    let mut result = 0u8;
    let mut left = left;
    let mut right = right;
    while right > 0 {
        if (right & 1) == 1 {
            result ^= left;
        }
        left = xtime(left);
        right >>= 1;
    }
    result
}

/// Invers multiplikatif di GF(2⁸), dihitung sebagai `value^254`.
///
/// Setiap elemen bukan nol memenuhi `a^255 = 1`, jadi `a^254` adalah inversnya.
/// Bentuk pangkat dipakai alih-alih mencoba 1..=255 sampai ketemu supaya tidak
/// ada cabang "tidak ditemukan" yang harus dijelaskan; untuk `value = 0`
/// hasilnya 0, dan itu memang yang dipakai S-box AES.
const fn inverse(value: u8) -> u8 {
    let mut result = 1u8;
    let mut base = value;
    let mut exponent = 254u16;
    while exponent > 0 {
        if (exponent & 1) == 1 {
            result = gmul(result, base);
        }
        base = gmul(base, base);
        exponent >>= 1;
    }
    result
}

/// S-box AES: invers di GF(2⁸) lalu transformasi affine.
const fn build_sbox() -> [u8; 256] {
    let mut sbox = [0u8; 256];
    let mut index = 0usize;
    while index < 256 {
        let mut value = inverse(index as u8);
        let mut affine = value;
        let mut shift = 0;
        while shift < 4 {
            value = value.rotate_left(1);
            affine ^= value;
            shift += 1;
        }
        sbox[index] = affine ^ 0x63;
        index += 1;
    }
    sbox
}

/// Tabel kebalikan S-box, disusun dengan menaruh tiap indeks di kolom nilainya.
const fn build_inv_sbox() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut index = 0usize;
    while index < 256 {
        table[SBOX[index] as usize] = index as u8;
        index += 1;
    }
    table
}

/// Tabel `gmul(x, factor)` untuk semua x — dipakai InvMixColumns.
const fn build_mul_table(factor: u8) -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut index = 0usize;
    while index < 256 {
        table[index] = gmul(index as u8, factor);
        index += 1;
    }
    table
}

const fn build_rcon() -> [u8; ROUNDS] {
    let mut rcon = [0u8; ROUNDS];
    let mut value = 1u8;
    let mut index = 0;
    while index < ROUNDS {
        rcon[index] = value;
        value = xtime(value);
        index += 1;
    }
    rcon
}

/// Cipher AES-128 dengan kunci putaran yang sudah diekspansi.
///
/// Dibuat sekali per kunci dan dipakai untuk semua segmen yang memakai kunci
/// itu: ekspansi kunci jauh lebih mahal daripada satu blok, dan playlist
/// biasanya menyebut satu URI kunci untuk ratusan segmen.
pub struct Aes128 {
    /// 44 word hasil `KeyExpansion` (FIPS-197 §5.2).
    words: [[u8; 4]; WORDS],
}

impl Aes128 {
    pub fn new(key: &[u8; KEY_SIZE]) -> Self {
        let mut words = [[0u8; 4]; WORDS];
        // `as_chunks`, bukan `chunks_exact`: ukurannya konstan, jadi tiap
        // potongannya langsung bertipe `[u8; 4]` — word kuncinya persis empat
        // byte dan tidak ada ekor yang perlu diperiksa.
        for (word, chunk) in words.iter_mut().zip(key.as_chunks::<4>().0) {
            word.copy_from_slice(chunk);
        }
        // `while`, bukan `for index in 4..WORDS`: tiap langkah membaca
        // `words[index - 1]` dan `words[index - 4]` sambil menulis
        // `words[index]`, yang tidak bisa dilakukan lewat iterator tanpa
        // meminjam array-nya dua kali.
        let mut index = 4;
        while index < WORDS {
            let mut temp = words[index - 1];
            if index % 4 == 0 {
                // RotWord, lalu SubWord, lalu XOR dengan RCON.
                temp.rotate_left(1);
                for byte in temp.iter_mut() {
                    *byte = SBOX[*byte as usize];
                }
                temp[0] ^= RCON[index / 4 - 1];
            }
            let previous = words[index - 4];
            words[index] = [
                previous[0] ^ temp[0],
                previous[1] ^ temp[1],
                previous[2] ^ temp[2],
                previous[3] ^ temp[3],
            ];
            index += 1;
        }
        Aes128 { words }
    }

    /// Dekripsi satu blok di tempat (`InvCipher`, FIPS-197 §5.3).
    ///
    /// Urutannya cermin dari enkripsi: kunci putaran terakhir lebih dulu, lalu
    /// per putaran InvShiftRows → InvSubBytes → AddRoundKey → InvMixColumns,
    /// dengan InvMixColumns dilewati di putaran terakhir dan tiga langkah
    /// penutup tanpa campuran kolom.
    fn decrypt_block(&self, block: &mut [u8; BLOCK_SIZE]) {
        self.add_round_key(block, ROUNDS);
        for round in (1..ROUNDS).rev() {
            inv_shift_rows(block);
            inv_sub_bytes(block);
            self.add_round_key(block, round);
            inv_mix_columns(block);
        }
        inv_shift_rows(block);
        inv_sub_bytes(block);
        self.add_round_key(block, 0);
    }

    /// Dekripsi SATU blok ciphertext CBC, lalu majukan IV ke blok ciphertext itu.
    ///
    /// IV yang ikut dimajukan inilah yang membuat fungsi ini bisa dipanggil
    /// berulang dari aliran byte yang datang sedikit demi sedikit — tidak ada
    /// state lain yang perlu disimpan antar blok, dan tidak ada alasan untuk
    /// menahan seluruh segmen di memori sebelum menulis apa pun.
    pub fn cbc_decrypt_block(
        &self,
        cipher_block: &[u8; BLOCK_SIZE],
        iv: &mut [u8; BLOCK_SIZE],
    ) -> [u8; BLOCK_SIZE] {
        let mut block = *cipher_block;
        self.decrypt_block(&mut block);
        let mut plain = [0u8; BLOCK_SIZE];
        for (index, byte) in plain.iter_mut().enumerate() {
            *byte = block[index] ^ iv[index];
        }
        *iv = *cipher_block;
        plain
    }

    fn add_round_key(&self, state: &mut [u8; BLOCK_SIZE], round: usize) {
        // `state[4 * kolom + baris]`: satu word kunci = satu kolom state.
        for (index, byte) in state.iter_mut().enumerate() {
            *byte ^= self.words[round * 4 + index / 4][index % 4];
        }
    }
}

/// Buang padding PKCS#7 dari blok TERAKHIR plaintext, kembalikan panjang aslinya.
///
/// PKCS#7 menambahkan N byte bernilai N. Karena N paling banyak 16 — sepanjang
/// satu blok — seluruh padding selalu berada di blok terakhir, jadi memeriksa
/// satu blok itu cukup. Plaintext yang panjangnya sudah kelipatan 16 tetap
/// mendapat satu blok penuh padding, dan itu sebabnya "byte terakhir nol" bukan
/// padding yang sah.
///
/// Padding yang tidak sah hampir selalu berarti kuncinya salah. Itu sebabnya
/// kegagalan ini dilaporkan apa adanya dan tidak pernah dianggap kegagalan
/// sementara: mencoba lagi dengan kunci yang sama tidak akan mengubah apa pun,
/// dan user lebih butuh tahu bahwa kuncinya keliru daripada menunggu retry.
pub fn strip_pkcs7(last_block: &[u8; BLOCK_SIZE]) -> Result<usize> {
    let pad = last_block[BLOCK_SIZE - 1] as usize;
    if pad == 0 || pad > BLOCK_SIZE {
        bail!("byte terakhir 0x{pad:02x}, di luar 0x01..0x10");
    }
    let keep = BLOCK_SIZE - pad;
    let padding = &last_block[keep..];
    if padding.iter().any(|byte| *byte as usize != pad) {
        bail!("{pad} byte terakhir tidak semuanya 0x{pad:02x}");
    }
    Ok(keep)
}

fn inv_sub_bytes(state: &mut [u8; BLOCK_SIZE]) {
    for byte in state.iter_mut() {
        *byte = INV_SBOX[*byte as usize];
    }
}

/// InvShiftRows: baris ke-r digeser KANAN sejauh r byte (baris 0 tetap).
fn inv_shift_rows(state: &mut [u8; BLOCK_SIZE]) {
    let source = *state;
    for (index, byte) in state.iter_mut().enumerate() {
        let row = index % 4;
        let column = index / 4;
        *byte = source[4 * ((column + 4 - row) % 4) + row];
    }
}

/// InvMixColumns: campur empat byte tiap kolom dengan polinomial `14, 11, 13, 9`.
fn inv_mix_columns(state: &mut [u8; BLOCK_SIZE]) {
    let source = *state;
    for (column, target) in state.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let mixed = inv_mix_column(&source[4 * column..4 * column + 4]);
        target.copy_from_slice(&mixed);
    }
}

fn inv_mix_column(column: &[u8]) -> [u8; 4] {
    let a = column[0] as usize;
    let b = column[1] as usize;
    let c = column[2] as usize;
    let d = column[3] as usize;
    [
        MUL14[a] ^ MUL11[b] ^ MUL13[c] ^ MUL9[d],
        MUL9[a] ^ MUL14[b] ^ MUL11[c] ^ MUL13[d],
        MUL13[a] ^ MUL9[b] ^ MUL14[c] ^ MUL11[d],
        MUL11[a] ^ MUL13[b] ^ MUL9[c] ^ MUL14[d],
    ]
}

// Arah enkripsi. Tidak dipakai produksi — HLS hanya butuh dekripsi — jadi
// seluruh bagian ini hanya ada saat tes, dan karena itu tidak pernah jadi
// `dead_code` di build release. Fungsinya sebagai pasangan round-trip: kalau
// `decrypt(encrypt(x)) != x`, ada yang salah di salah satu arah.
#[cfg(test)]
impl Aes128 {
    fn encrypt_block(&self, block: &mut [u8; BLOCK_SIZE]) {
        self.add_round_key(block, 0);
        for round in 1..=ROUNDS {
            sub_bytes(block);
            shift_rows(block);
            if round != ROUNDS {
                mix_columns(block);
            }
            self.add_round_key(block, round);
        }
    }
}

#[cfg(test)]
fn sub_bytes(state: &mut [u8; BLOCK_SIZE]) {
    for byte in state.iter_mut() {
        *byte = SBOX[*byte as usize];
    }
}

#[cfg(test)]
fn shift_rows(state: &mut [u8; BLOCK_SIZE]) {
    let source = *state;
    for (index, byte) in state.iter_mut().enumerate() {
        let row = index % 4;
        let column = index / 4;
        *byte = source[4 * ((column + row) % 4) + row];
    }
}

#[cfg(test)]
fn mix_columns(state: &mut [u8; BLOCK_SIZE]) {
    let source = *state;
    for (column, target) in state.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let mixed = mix_column(&source[4 * column..4 * column + 4]);
        target.copy_from_slice(&mixed);
    }
}

/// Satu kolom MixColumns.
///
/// `3·a` ditulis sebagai `xtime(a) ^ a`, lalu `2·a0 ^ 3·a1 ^ a2 ^ a3` disusun
/// ulang jadi `a0 ^ (a0^a1^a2^a3) ^ xtime(a0^a1)`. Hasilnya sama persis, dan
/// penyusunan ulang itu boleh karena `xtime` linear terhadap XOR.
#[cfg(test)]
fn mix_column(column: &[u8]) -> [u8; 4] {
    let mix = column[0] ^ column[1] ^ column[2] ^ column[3];
    [
        column[0] ^ mix ^ xtime(column[0] ^ column[1]),
        column[1] ^ mix ^ xtime(column[1] ^ column[2]),
        column[2] ^ mix ^ xtime(column[2] ^ column[3]),
        column[3] ^ mix ^ xtime(column[3] ^ column[0]),
    ]
}

#[cfg(test)]
mod tests {
    use super::{
        build_inv_sbox, build_sbox, gmul, inverse, strip_pkcs7, xtime, Aes128, BLOCK_SIZE,
        INV_SBOX, KEY_SIZE, MUL9, RCON, ROUNDS, SBOX, WORDS,
    };
    use anyhow::Result;

    /// Hex tanpa spasi → byte, supaya vektor terbitan bisa ditulis persis seperti
    /// di dokumennya dan mudah dibandingkan dengan sumbernya.
    fn hex(text: &str) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(text.len() / 2);
        for index in (0..text.len()).step_by(2) {
            let pair = &text[index..index + 2];
            bytes.push(u8::from_str_radix(pair, 16).expect("hex sah"));
        }
        bytes
    }

    fn block(text: &str) -> [u8; BLOCK_SIZE] {
        hex(text).try_into().expect("16 byte")
    }

    fn kunci(text: &str) -> [u8; KEY_SIZE] {
        hex(text).try_into().expect("16 byte")
    }

    /// Dekripsi CBC blok demi blok, TANPA memeriksa padding.
    ///
    /// Vektor SP 800-38A memang tidak ber-padding: byte terakhir plaintext-nya
    /// kebetulan `0x10` tapi lima belas byte di depannya bukan, jadi memaksa
    /// unpad atas vektor itu akan gagal dan menyembunyikan yang sedang diuji.
    fn decrypt_blocks(key: &[u8; KEY_SIZE], iv: &[u8; BLOCK_SIZE], data: &[u8]) -> Vec<u8> {
        let aes = Aes128::new(key);
        let mut iv = *iv;
        let mut plain: Vec<u8> = Vec::with_capacity(data.len());
        for cipher_block in data.as_chunks::<BLOCK_SIZE>().0 {
            let plain_block = aes.cbc_decrypt_block(cipher_block, &mut iv);
            plain.extend_from_slice(&plain_block);
        }
        plain
    }

    /// Jalur lengkap yang dipakai segmen HLS: CBC lalu buang padding PKCS#7.
    fn decrypt_all(key: &[u8; KEY_SIZE], iv: &[u8; BLOCK_SIZE], data: &[u8]) -> Result<Vec<u8>> {
        let mut plain = decrypt_blocks(key, iv, data);
        let last_start = plain.len() - BLOCK_SIZE;
        let tail: [u8; BLOCK_SIZE] = plain[last_start..].try_into().expect("satu blok");
        let keep = strip_pkcs7(&tail)?;
        plain.truncate(last_start + keep);
        Ok(plain)
    }

    /// IV bawaan HLS: nomor urut segmen sebagai angka 128 bit big-endian
    /// (RFC 8216 §5.2). Ditulis di sini supaya tes memakai aturan yang sama
    /// dengan kode produksinya.
    fn sequence_iv(sequence: u64) -> [u8; BLOCK_SIZE] {
        let mut iv = [0u8; BLOCK_SIZE];
        let tail = BLOCK_SIZE - 8;
        iv[tail..].copy_from_slice(&sequence.to_be_bytes());
        iv
    }

    /// Pembangkit angka acak deterministik (LCG).
    ///
    /// Tes round-trip butuh banyak kunci berbeda, tapi `rand` bukan dependensi
    /// proyek ini dan tes yang tidak bisa diulang sama persis sulit diperiksa.
    /// LCG cukup: yang dibutuhkan bukan keacakan kriptografis, melainkan input
    /// yang bervariasi.
    struct Acak(u64);

    /// Pengali dan penambah LCG 64 bit (Knuth, MMIX).
    const LCG_MUL: u64 = 6_364_136_223_846_793_005;
    const LCG_ADD: u64 = 1;

    impl Acak {
        fn next_block(&mut self) -> [u8; BLOCK_SIZE] {
            let mut block = [0u8; BLOCK_SIZE];
            for byte in block.iter_mut() {
                self.0 = self.0.wrapping_mul(LCG_MUL).wrapping_add(LCG_ADD);
                // Bit tengah, bukan bit rendah: bit rendah LCG punya periode
                // pendek dan akan membuat byte bersebelahan berkorelasi.
                *byte = (self.0 >> 33) as u8;
            }
            block
        }
    }

    // ── Tabel yang dihitung saat kompilasi ─────────────────────────────

    #[test]
    fn the_sbox_matches_published_values_and_is_a_permutation() {
        // Nilai terbitan yang dikenal luas dari tabel AES.
        assert_eq!(SBOX[0x00], 0x63);
        assert_eq!(SBOX[0x01], 0x7c);
        assert_eq!(SBOX[0x53], 0xed);
        assert_eq!(SBOX[0x7f], 0xd2);
        assert_eq!(SBOX[0xff], 0x16);
        // Bijektif: tiap byte keluar tepat satu kali. Kalau invers di GF(2⁸)
        // salah, sifat inilah yang pertama rusak.
        let mut seen = [false; 256];
        for value in SBOX {
            assert!(!seen[value as usize], "S-box tidak bijektif di {value}");
            seen[value as usize] = true;
        }
        assert_eq!(build_sbox(), SBOX, "konstanta = hasil fungsinya");
    }

    #[test]
    fn the_inverse_sbox_really_inverts_the_sbox() {
        for index in 0..256usize {
            assert_eq!(INV_SBOX[SBOX[index] as usize] as usize, index);
            assert_eq!(SBOX[INV_SBOX[index] as usize] as usize, index);
        }
        assert_eq!(build_inv_sbox(), INV_SBOX);
    }

    #[test]
    fn the_multiplication_tables_agree_with_field_multiplication() {
        // 9·x harus sama dengan xtime(xtime(xtime(x))) ^ x, dan 9·1 = 9.
        assert_eq!(MUL9[1], 9);
        assert_eq!(MUL9[0], 0);
        // Tabelnya dibaca lewat iterator, bukan `for index in 0..256` yang
        // lalu dipakai mengindeks `MUL9` lagi — `enumerate` memberi keduanya.
        for (index, &nine) in MUL9.iter().enumerate() {
            let value = index as u8;
            let two = xtime(value);
            let four = xtime(two);
            let eight = xtime(four);
            assert_eq!(nine, eight ^ value, "9·{value}");
        }
        // Sifat lapangan yang harus tetap berlaku: a·1 = a dan a·0 = 0.
        for index in 0..256usize {
            assert_eq!(gmul(index as u8, 1), index as u8);
            assert_eq!(gmul(index as u8, 0), 0);
        }
        // Invers yang dipakai membangun S-box: a · invers(a) = 1 untuk a != 0.
        for index in 1..256usize {
            let product = gmul(index as u8, inverse(index as u8));
            assert_eq!(product, 1, "invers {index}");
        }
    }

    #[test]
    fn rcon_are_the_powers_of_two_reduced_in_the_field() {
        let expected: [u8; ROUNDS] = [1, 2, 4, 8, 16, 32, 64, 128, 0x1b, 0x36];
        assert_eq!(expected, RCON);
        assert_eq!(ROUNDS, 10);
        assert_eq!(WORDS, 44);
    }

    // ── Vektor terbitan ────────────────────────────────────────────────

    #[test]
    fn fips_197_single_block_in_both_directions() {
        // Kunci dan plaintext contoh FIPS-197. Arah dekripsinya (§5.3) adalah
        // jalur produksi; arah enkripsinya hanya ada untuk round-trip.
        let aes = Aes128::new(&kunci("000102030405060708090a0b0c0d0e0f"));
        let mut data = block("69c4e0d86a7b0430d8cdb78070b4c55a");
        aes.decrypt_block(&mut data);
        assert_eq!(hex("00112233445566778899aabbccddeeff"), data);

        let mut back = block("00112233445566778899aabbccddeeff");
        aes.encrypt_block(&mut back);
        assert_eq!(hex("69c4e0d86a7b0430d8cdb78070b4c55a"), back);
    }

    #[test]
    fn the_zero_key_vector_matches_the_published_constant() {
        // Kunci nol atas blok nol: konstanta yang dipakai banyak implementasi
        // untuk memeriksa dirinya sendiri.
        let aes = Aes128::new(&[0u8; KEY_SIZE]);
        let mut data = block("66e94bd4ef8a2c3b884cfa59ca342b2e");
        aes.decrypt_block(&mut data);
        assert_eq!([0u8; BLOCK_SIZE], data);
    }

    #[test]
    fn sp800_38a_cbc_decrypt_vector() {
        // SP 800-38A F.2.1 "CBC-AES128.Decrypt", empat blok penuh.
        let aes_key = kunci("2b7e151628aed2a6abf7158809cf4f3c");
        let iv = block("000102030405060708090a0b0c0d0e0f");
        let cipher = hex("7649abac8119b246cee98e9b12e9197d\
             5086cb9b507219ee95db113a917678b2\
             73bed6b8e3c1743b7116e69e22229516\
             3ff1caa1681fac09120eca307586e1a7");
        let expected = hex("6bc1bee22e409f96e93d7e117393172a\
             ae2d8a571e03ac9c9eb76fac45af8e51\
             30c81c46a35ce411e5fbc1191a0a52ef\
             f69f2445df4f9b17ad2b417be66c3710");
        assert_eq!(expected, decrypt_blocks(&aes_key, &iv, &cipher));
    }

    #[test]
    fn the_iv_chain_advances_to_the_previous_ciphertext_block() {
        // `cbc_decrypt_block` menyimpan blok ciphertext sebagai IV berikutnya.
        // Kalau itu terlupa, blok pertama tetap benar dan sisanya jadi sampah —
        // kegagalan yang tidak kelihatan kalau hanya satu blok yang diuji.
        let aes_key = kunci("2b7e151628aed2a6abf7158809cf4f3c");
        let cipher = hex("7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2");
        let aes = Aes128::new(&aes_key);
        let mut running = block("000102030405060708090a0b0c0d0e0f");
        let mut plain: Vec<u8> = Vec::new();
        for cipher_block in cipher.as_chunks::<BLOCK_SIZE>().0 {
            let plain_block = aes.cbc_decrypt_block(cipher_block, &mut running);
            plain.extend_from_slice(&plain_block);
        }
        let tail_start = cipher.len() - BLOCK_SIZE;
        let mut last_cipher = [0u8; BLOCK_SIZE];
        last_cipher.copy_from_slice(&cipher[tail_start..]);
        assert_eq!(last_cipher, running, "IV maju ke blok ciphertext terakhir");
        assert_eq!(plain.len(), 2 * BLOCK_SIZE);
    }

    #[test]
    fn only_the_first_block_depends_on_the_iv() {
        // Sifat CBC yang justru membuat IV salah bisa dikenali: kesalahannya
        // berhenti di blok pertama.
        let aes_key = kunci("2b7e151628aed2a6abf7158809cf4f3c");
        let cipher = hex("7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2");
        let asli = decrypt_blocks(
            &aes_key,
            &block("000102030405060708090a0b0c0d0e0f"),
            &cipher,
        );
        let lain = decrypt_blocks(
            &aes_key,
            &block("ff0102030405060708090a0b0c0d0e0f"),
            &cipher,
        );
        assert_ne!(asli[..16], lain[..16], "blok pertama bergantung IV");
        assert_eq!(asli[16..], lain[16..], "blok kedua tidak");
    }

    #[test]
    fn decrypting_undoes_encrypting_for_many_random_keys() {
        // Round-trip: pasangan yang saling memeriksa. Vektor terbitan di atas
        // hanya menyebut satu kunci; yang ini menyebut lima ratus.
        let mut acak = Acak(0x2545f4914f6cdd1d);
        for _ in 0..500 {
            let aes_key = acak.next_block();
            let plain = acak.next_block();
            let aes = Aes128::new(&aes_key);
            let mut cipher = plain;
            aes.encrypt_block(&mut cipher);
            let mut back = cipher;
            aes.decrypt_block(&mut back);
            assert_eq!(plain, back);
        }
    }

    // ── Bentuk yang dipakai segmen HLS ─────────────────────────────────

    #[test]
    fn short_segments_round_trip_through_padding() {
        // Bentuk nyata segmen HLS: plaintext yang BUKAN kelipatan 16, dienkripsi
        // dengan IV = nomor urut segmen. Ciphertext-nya dibuat implementasi AES
        // lain yang berdiri sendiri.
        let aes_key = b"0123456789abcdef";
        let cases = [
            (0u64, "bf9970ef08619e83d1ff08b9e81d9b89", &b"AAAA"[..]),
            (1, "1bf5fa3cd079139ad338daa42e1d45dd", &b"BBBBBB"[..]),
            (2, "ab6ce4939524ba2ebf3fef269e0c1c68", &b"CC"[..]),
        ];
        for (sequence, cipher_text, plain) in cases {
            let iv = sequence_iv(sequence);
            let cipher = hex(cipher_text);
            let result = decrypt_all(aes_key, &iv, &cipher).expect("padding sah");
            assert_eq!(plain, result.as_slice(), "segmen urutan {sequence}");
        }
    }

    #[test]
    fn media_sequence_shifts_the_default_iv() {
        // `#EXT-X-MEDIA-SEQUENCE:5` berarti segmen PERTAMA playlist bernomor 5,
        // jadi IV-nya 5 — bukan 0. Playlist live yang digeser adalah kasus
        // normal, dan memakai 0 di sini menghasilkan sampah di tiap segmen.
        let aes_key = b"0123456789abcdef";
        let cases = [
            (5u64, "0ac167e753a2f2a76e895ab7aad471b3", &b"EEEE"[..]),
            (6, "3129f1599fd2cf8cea093da0ef660c21", &b"FFFFFFFFFF"[..]),
        ];
        for (sequence, cipher_text, plain) in cases {
            let cipher = hex(cipher_text);
            let iv = sequence_iv(sequence);
            let result = decrypt_all(aes_key, &iv, &cipher).expect("padding sah");
            assert_eq!(plain, result.as_slice(), "segmen urutan {sequence}");
        }
    }

    #[test]
    fn a_plaintext_that_is_exactly_one_block_still_gets_a_padding_block() {
        // Akibat langsung aturan PKCS#7: segmen 16 byte jadi 32 byte ciphertext.
        // Ciphertext yang panjangnya SAMA dengan plaintext berarti enkripsinya
        // bukan PKCS#7, dan memotongnya akan menghilangkan 16 byte terakhir.
        let aes_key = b"0123456789abcdef";
        let cipher = hex("f1cdcb107d4a9e9136a54e561c0e43ee\
             28fda0f34d43d449c0e274998a75187e");
        let iv = sequence_iv(1);
        let plain = decrypt_all(aes_key, &iv, &cipher).expect("padding sah");
        assert_eq!(b"0123456789abcdef".as_slice(), plain.as_slice());
        assert_eq!(cipher.len(), 2 * BLOCK_SIZE);
    }

    #[test]
    fn a_multi_block_segment_decrypts_across_every_block() {
        // Segmen sungguhan berukuran ratusan kilobyte, jadi jalur yang diuji
        // harus lebih dari satu blok: di situlah rantai IV bekerja.
        let aes_key = b"0123456789abcdef";
        let cipher = hex("815b697bfb386c7e247bc856a3928371\
             299ba4aa8103eaa2355c80bba25d35ac\
             1f19c7eb49268f3b437d8f2f0c0e46ed\
             77b6e60083619090d9faa9b5815f86a7\
             0336f3b6856bff1acb725fa9f129fb2a\
             351c8924302fb974bf95421e07983fb7\
             e1c4b7ba57fdf57ffedeb32f31cd3f59");
        let iv = sequence_iv(0);
        let plain = decrypt_all(aes_key, &iv, &cipher).expect("padding sah");
        assert_eq!(plain.len(), 100);
        // Plaintext-nya deret `(i * 7 + 3) % 256`: pola yang mudah dilihat salah.
        let mut expected = Vec::with_capacity(100);
        for index in 0..100u32 {
            expected.push(((index * 7 + 3) % 256) as u8);
        }
        assert_eq!(expected, plain);
    }

    // ── Padding ditolak, bukan dipotong diam-diam ──────────────────────

    #[test]
    fn invalid_padding_is_reported_instead_of_silently_truncating() {
        // Byte terakhir 0 tidak pernah sah: padding minimal satu byte.
        let zero_pad = [0u8; BLOCK_SIZE];
        assert!(strip_pkcs7(&zero_pad).is_err());
        // 0x11 = 17, lebih panjang daripada satu blok.
        let too_big = [0x11u8; BLOCK_SIZE];
        assert!(strip_pkcs7(&too_big).is_err());
        // Jumlahnya benar tapi isinya tidak seragam.
        let mut uneven = [4u8; BLOCK_SIZE];
        uneven[BLOCK_SIZE - 3] = 9;
        let error = strip_pkcs7(&uneven).expect_err("padding rusak ditolak");
        assert!(error.to_string().contains("tidak semuanya"), "{error}");
        // Yang sah: empat byte terakhir bernilai 4.
        let valid = [4u8; BLOCK_SIZE];
        assert_eq!(strip_pkcs7(&valid).expect("padding sah"), 12);
        // Blok penuh padding berarti blok terakhir plaintext-nya kosong.
        let full = [BLOCK_SIZE as u8; BLOCK_SIZE];
        assert_eq!(strip_pkcs7(&full).expect("padding sah"), 0);
    }

    #[test]
    fn a_wrong_key_shows_up_as_bad_padding() {
        // Kegagalan paling umum di lapangan: URI kunci mengembalikan halaman
        // HTML, atau kunci satu segmen dipakai untuk segmen lain. Gejalanya
        // harus berupa pesan yang menyebut padding — bukan berkas video rusak
        // yang membuat user mengira unduhannya berhasil.
        let cipher = hex("bf9970ef08619e83d1ff08b9e81d9b89");
        let iv = sequence_iv(0);
        let salah = decrypt_all(b"kunci-kedua-1234", &iv, &cipher);
        let error = salah.expect_err("kunci salah harus gagal");
        assert!(error.to_string().contains("0x4b"), "{error}");
    }
}
