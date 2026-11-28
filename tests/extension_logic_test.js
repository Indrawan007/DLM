#!/usr/bin/env node
// Uji logika murni di browser/extension/background.js (dijalankan CI, bukan
// `cargo test` dan bukan `node --check` yang hanya memeriksa sintaks).
//
// Yang dijaga di sini adalah dua aturan yang tidak terlihat dari sintaks dan
// gampang rusak tanpa disadari:
//
//   1. Batas nama berkas usulan dihitung dalam BYTE UTF-8, bukan jumlah
//      karakter — sama seperti MAX_HINT_LEN di src/download.rs. Kalau
//      melenceng, hint lolos di ekstensi lalu dibuang diam-diam oleh DLM.
//   2. Karakter kontrol DITOLAK utuh, bukan dibersihkan — protokol socket DLM
//      satu baris per request, jadi CR/LF bisa memecah satu request menjadi
//      dua dan menyelundupkan URL lain ke antrian unduh.
//
// background.js dijalankan di dalam vm dengan chrome API berupa stub, lalu
// fungsi murninya diambil. Tidak ada DOM dan tidak ada jaringan.
//
// Jalankan:  node tests/extension_logic_test.js

"use strict";

const fs = require("fs");
const path = require("path");
const vm = require("vm");

const REPO = path.dirname(__dirname);
const BG = path.join(REPO, "browser", "extension", "background.js");

// Stub serba-bisa: setiap akses properti mengembalikan dirinya sendiri, dan
// setiap pemanggilan mengembalikan undefined. Cukup untuk memuat
// background.js — yang diuji di sini hanya fungsi murni, bukan listener-nya.
function stubApi() {
    const target = function () {};
    return new Proxy(target, {
        get(object, property) {
            if (!(property in object)) {
                object[property] = stubApi();
            }
            return object[property];
        },
        apply() {
            return undefined;
        }
    });
}

const sandbox = {
    chrome: stubApi(),
    TextEncoder: TextEncoder,
    console: { log() {}, warn() {}, error() {} }
};
vm.createContext(sandbox);
vm.runInContext(
    fs.readFileSync(BG, "utf8") +
        "\n;__exports = { cleanHint, truncateToBytes, MAX_HINT, cleanBandwidth, MAX_BANDWIDTH };",
    sandbox
);
const { cleanHint, truncateToBytes, MAX_HINT, cleanBandwidth, MAX_BANDWIDTH } = sandbox.__exports;

const encoder = new TextEncoder();
const bytes = (value) => encoder.encode(value).length;

let fails = 0;

function check(name, got, want) {
    const ok = got === want;
    if (!ok) {
        fails += 1;
    }
    console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
    if (!ok) {
        console.log(`      got=${JSON.stringify(got)}`);
        console.log(`      want=${JSON.stringify(want)}`);
    }
}

// ── 1. nilai yang sah diteruskan (dengan trim) ───────────────────────────
check("judul biasa diteruskan", cleanHint("Judul Video"), "Judul Video");
check("spasi di ujung dibuang", cleanHint("  Judul Video  "), "Judul Video");
check("judul non-ASCII utuh", cleanHint("Belajar Rust — Episode 3"), "Belajar Rust — Episode 3");

// ── 2. nilai yang bukan string ditolak ───────────────────────────────────
for (const value of [42, null, undefined, {}, [], true]) {
    check(`bukan string ditolak: ${JSON.stringify(value)}`, cleanHint(value), null);
}

// ── 3. nilai kosong ditolak ──────────────────────────────────────────────
for (const value of ["", "   ", "\n", "\t"]) {
    check(`kosong ditolak: ${JSON.stringify(value)}`, cleanHint(value), null);
}

// ── 4. karakter kontrol ditolak utuh, bukan dirapikan ────────────────────
// Yang paling berbahaya CR/LF: satu baris bisa pecah jadi dua request.
for (const value of [
    'a\n{"url":"https://evil.test/x"}',
    "a\rb",
    "a\tb",
    "judul\u007f",
    // C1 control (U+0080-U+009F) — `char::is_control()` di Rust menolaknya
    // juga, jadi ekstensi tidak boleh mengirimnya.
    "judul\u0085",
    "judul\u009f"
]) {
    check(`karakter kontrol ditolak: ${JSON.stringify(value)}`, cleanHint(value), null);
}

// ── 5. batas BYTE, bukan batas karakter ──────────────────────────────────
check("256 byte ASCII diterima", bytes(cleanHint("a".repeat(256))), 256);
check(
    "300 byte ASCII dipotong jadi 256",
    bytes(cleanHint("a".repeat(300))),
    MAX_HINT
);
// 200 karakter "é" = 400 byte: jumlah karakternya di bawah batas, tapi
// byte-nya lewat. Perhitungan berbasis karakter akan meloloskan ini.
const accented = cleanHint("é".repeat(200));
check("é: 200 karakter (400 byte) dipotong", accented.length, 128);
check("é: hasil potongan tepat 256 byte", bytes(accented), MAX_HINT);

// ── 6. pasangan surrogate tidak boleh terpenggal ─────────────────────────
// Emoji adalah 4 byte UTF-8 dari sepasang surrogate UTF-16. Potongan yang
// berhenti di tengah pasangan menghasilkan U+FFFD di sisi DLM.
//
// Catatan: mengecek rentang surrogate saja TIDAK cukup — emoji yang utuh juga
// terdiri dari satuan kode di rentang itu. Yang dicari adalah surrogate yang
// tidak berpasangan.
function hasLoneSurrogate(value) {
    for (let i = 0; i < value.length; i++) {
        const code = value.charCodeAt(i);
        if (code >= 0xd800 && code <= 0xdbff) {
            const next = value.charCodeAt(i + 1);
            if (!(next >= 0xdc00 && next <= 0xdfff)) {
                return true;
            }
            i += 1;
        } else if (code >= 0xdc00 && code <= 0xdfff) {
            return true;
        }
    }
    return false;
}

const emoji = cleanHint("🎬".repeat(100));
check("emoji: 400 byte dipotong ke 256", bytes(emoji), MAX_HINT);
check("emoji: hasilnya 64 utuh", emoji.length, 128);
check("emoji: tidak ada surrogate yatim", hasLoneSurrogate(emoji), false);
check("emoji: tidak ada U+FFFD", emoji.includes("\ufffd"), false);

// Batas yang jatuh persis di tengah pasangan surrogate.
const odd = truncateToBytes("🎬🎬", 6);
check("potongan 6 byte dari dua emoji jadi satu emoji", odd, "🎬");
check("potongan itu tidak menyisakan surrogate yatim", hasLoneSurrogate(odd), false);
// Pembanding: potongan yang sengaja berhenti di tengah pasangan memang
// menghasilkan surrogate yatim, jadi pemeriksaannya bukan sekadar selalu false.
check("pemeriksa surrogate yatim benar-benar mendeteksi", hasLoneSurrogate("🎬".slice(0, 1)), true);

// ── 7. truncateToBytes tidak mengubah yang sudah muat ────────────────────
check("teks pendek tidak berubah", truncateToBytes("kabar.mp4", 256), "kabar.mp4");
check("tepat di batas tidak berubah", truncateToBytes("a".repeat(MAX_HINT), MAX_HINT), "a".repeat(MAX_HINT));

// ── 8. batas bitrate pilihan user ────────────────────────────────────────
// Panel mengirim SATU angka (bit/detik) sesudah user memilih kualitas
// maksimum. Yang tidak masuk akal dibuang di sini, bukan diteruskan: bagi DLM
// tidak ada key `max_bandwidth` berarti "kualitas terbaik", sedangkan 0
// berarti "tidak ada variant yang cukup murah" dan hasilnya kualitas TERENDAH.
// Salah terusan satu angka kecil itu berubah jadi unduhan yang jauh lebih jelek.
check("angka bulat positif diteruskan", cleanBandwidth(1500000), 1500000);
check("tepat di batas atas diteruskan", cleanBandwidth(MAX_BANDWIDTH), MAX_BANDWIDTH);
check("di atas batas atas dibuang", cleanBandwidth(MAX_BANDWIDTH + 1), null);
// Angka dari halaman bisa datang sebagai string; JavaScript tidak punya tipe
// bilangan bulat, jadi yang diterima di sini selalu dinormalkan jadi number.
check("string angka dinormalkan", cleanBandwidth("1500000"), 1500000);
check("0 dibuang: itu batas terendah, bukan otomatis", cleanBandwidth(0), null);
for (const value of [-1, 1.5, NaN, Infinity, null, undefined, "", {}, [], true, false]) {
    check(`tidak masuk akal dibuang: ${String(value)}`, cleanBandwidth(value), null);
}
// Pembanding: kalau pemeriksaannya selalu mengembalikan null, semua di atas
// lulus tanpa membuktikan apa pun.
check("pemeriksa batas benar-benar bisa meloloskan angka", typeof cleanBandwidth(2500000), "number");

console.log(fails === 0 ? "\nSEMUA LULUS" : `\n${fails} GAGAL`);
process.exit(fails === 0 ? 0 : 1);
