#!/usr/bin/env node
// Uji perilaku takeover, klik kanan, dan pesan video/panel di
// browser/extension/background.js.
//
// Ekstensi dimuat ke dalam `vm` dengan objek `chrome` tiruan, lalu skenario
// yang paling berbahaya diuji satu per satu: urutan pause→kirim→cancel,
// fallback saat DLM mati (unduhan TIDAK boleh hilang), filter skema,
// deduplikasi id, dan penerusan pesan dlm-video (filename_hint, max_bandwidth,
// referer halaman vs sender popup). Ini bagian kode yang paling tidak bisa
// dijaga oleh `cargo test`, karena tidak ada compiler yang menjalankannya.
//
// Jalankan:  node tests/extension_test.js
"use strict";

const fs = require("fs");
const path = require("path");
const vm = require("vm");

const BACKGROUND = path.join(
    __dirname, "..", "browser", "extension", "background.js"
);

// chrome tiruan. `calls` mencatat urutan pemanggilan API supaya test bisa
// memastikan URUTANNYA, bukan hanya "ada yang dipanggil".
function makeEnv(opts = {}) {
    const calls = [];
    const listeners = {};
    const store = Object.assign({ takeover: true }, opts.storage || {});
    const respond = opts.respond || ((_msg, cb) => cb({ status: "ok" }));
    const state = opts.state || "in_progress";
    const timers = [];

    const chrome = {
        runtime: {
            lastError: undefined,
            sendNativeMessage(_host, msg, cb) {
                calls.push(["native", msg]);
                respond(msg, cb, chrome);
            },
            getURL: (p) => "chrome-extension://uji/" + p,
            onInstalled: { addListener() {} },
            onMessage: {
                addListener(fn) {
                    listeners.message = fn;
                },
            },
        },
        contextMenus: {
            removeAll(cb) {
                if (cb) cb();
            },
            create() {},
            onClicked: {
                addListener(fn) {
                    listeners.menu = fn;
                },
            },
        },
        cookies: {
            getAll(_q, cb) {
                cb(opts.cookies || []);
            },
        },
        downloads: {
            onCreated: {
                addListener(fn) {
                    listeners.created = fn;
                },
            },
            pause(id, cb) {
                calls.push(["pause", id]);
                if (cb) cb();
            },
            resume(id, cb) {
                calls.push(["resume", id]);
                if (cb) cb();
            },
            cancel(id, cb) {
                calls.push(["cancel", id]);
                if (opts.cancelFails) chrome.runtime.lastError = { message: "cancel gagal" };
                if (cb) cb();
                if (opts.cancelFails) chrome.runtime.lastError = undefined;
            },
            erase(q, cb) {
                calls.push(["erase", q.id]);
                if (cb) cb();
            },
            search(_q, cb) {
                cb([{ id: 1, state: state }]);
            },
        },
        notifications: {
            create(n) {
                calls.push(["notify", n.title]);
            },
        },
        storage: {
            local: {
                get(defaults, cb) {
                    cb(Object.assign({}, defaults, store));
                },
                set(v) {
                    Object.assign(store, v);
                },
            },
        },
    };

    const context = {
        chrome,
        console,
        // Batas waktunya puluhan detik; `ackDelay` memendekkannya untuk test
        // dan `timers` mencatat nilai aslinya.
        setTimeout: (fn, ms) => {
            timers.push(ms);
            return setTimeout(fn, opts.ackDelay === undefined ? ms : opts.ackDelay);
        },
        clearTimeout,
        URL,
        Promise,
        Set,
        Object,
        TextEncoder,
        navigator: opts.navigator,
    };
    context.globalThis = context;
    vm.createContext(context);
    vm.runInContext(fs.readFileSync(BACKGROUND, "utf8"), context, { filename: BACKGROUND });
    return { calls, listeners, store, timers };
}

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

let fails = 0;
function check(name, got, want) {
    const ok = JSON.stringify(got) === JSON.stringify(want);
    if (!ok) fails++;
    console.log(`${ok ? "PASS" : "FAIL"}  ${name}`);
    if (!ok) {
        console.log(`      got =${JSON.stringify(got)}`);
        console.log(`      want=${JSON.stringify(want)}`);
    }
}

const download = (over = {}) =>
    Object.assign(
        {
            id: 1,
            url: "https://contoh.test/berkas.iso",
            state: "in_progress",
            referrer: "https://contoh.test/halaman",
        },
        over
    );

(async () => {
    // 1. Jalur sukses: tahan → kirim → batalkan → hapus entri.
    {
        const { calls, listeners } = makeEnv();
        listeners.created(download());
        await sleep(30);
        check("takeover sukses: urutan pause→native→cancel→erase",
            calls.map((c) => c[0]), ["pause", "native", "cancel", "erase"]);
        check("takeover sukses: URL + referer terkirim",
            calls.find((c) => c[0] === "native")[1],
            {
                url: "https://contoh.test/berkas.iso",
                takeover: true,
                referer: "https://contoh.test/halaman",
            });
    }

    // 2. DLM mati (host tidak terpasang) → resume, TIDAK membatalkan.
    //    Ini jaminan "tidak ada berkas user yang hilang".
    {
        const { calls, listeners } = makeEnv({
            respond: (_msg, cb, chrome) => {
                chrome.runtime.lastError = { message: "host tidak ditemukan" };
                cb(undefined);
            },
        });
        listeners.created(download());
        await sleep(30);
        check("DLM mati: unduhan di-resume, tidak dibatalkan",
            calls.map((c) => c[0]), ["pause", "native", "resume"]);
    }

    // 3. Host tidak menjawab sama sekali → resume setelah timeout.
    {
        const { calls, listeners, timers } = makeEnv({ respond: () => {}, ackDelay: 60 });
        listeners.created(download({ id: 9 }));
        await sleep(20);
        check("host diam: unduhan tetap ditahan selama menunggu",
            calls.map((c) => c[0]), ["pause", "native"]);
        await sleep(80);
        check("host diam: resume setelah timeout",
            calls.map((c) => c[0]), ["pause", "native", "resume"]);

        // Ekstensi yang menyerah sebelum DLM dan host selesai memutuskan
        // membuat berkasnya diunduh dua kali: browser melanjutkan, DLM juga.
        const read = (file, pattern) =>
            Number(fs.readFileSync(path.join(__dirname, "..", file), "utf8").match(pattern)[1]);
        const server = read("src/server.rs", /HANDOFF_TIMEOUT_SECS: u64 = (\d+)/);
        const host = read("browser/dlm-host.py", /^TAKEOVER_TIMEOUT = (\d+)/m);
        const extension = timers[0] / 1000;
        check("urutan menyerah: DLM, lalu host, lalu ekstensi, semuanya < 30 dtk",
            server < host && host < extension && extension < 30, true);
    }

    // 3b. DLM hidup tapi servernya menolak (tautan sekali pakai, sesi habis).
    {
        const { calls, listeners } = makeEnv({
            respond: (_msg, cb) => cb({ status: "error", msg: "HTTP 403" }),
        });
        listeners.created(download({ id: 10 }));
        await sleep(30);
        check("DLM gagal mengambil: unduhan browser dilanjutkan, tidak dibatalkan",
            calls.map((c) => c[0]), ["pause", "native", "resume"]);
    }

    // 4. Sakelar popup dimatikan → tidak menyentuh unduhan sama sekali.
    {
        const { calls, listeners } = makeEnv({ storage: { takeover: false } });
        listeners.created(download());
        await sleep(30);
        check("sakelar ambil alih mati: tidak ada aksi", calls.length, 0);
    }

    // 5. Skema yang tidak bisa di-GET ulang oleh DLM.
    {
        const { calls, listeners } = makeEnv();
        listeners.created(download({ id: 2, url: "blob:https://contoh.test/abc" }));
        listeners.created(download({ id: 3, url: "data:text/plain,hi" }));
        await sleep(30);
        check("blob:/data: dilewati", calls.length, 0);
    }

    // 6. Manifest streaming (HLS/DASH) dilewati dari takeover otomatis:
    //    DASH tidak didukung, HLS ditangani lewat panel stream + pemilih kualitas.
    {
        const { calls, listeners } = makeEnv();
        listeners.created(download({ id: 4, url: "https://cdn.test/v/master.m3u8?token=a" }));
        listeners.created(download({ id: 5, url: "https://cdn.test/v/manifest.mpd" }));
        await sleep(30);
        check(".m3u8 dan .mpd dilewati dari takeover otomatis", calls.length, 0);
    }

    // 7. onCreated bisa terpanggil dua kali untuk id yang sama.
    {
        const { calls, listeners } = makeEnv();
        listeners.created(download());
        listeners.created(download());
        await sleep(40);
        check("id sama dua kali: hanya satu pesan native",
            calls.filter((c) => c[0] === "native").length, 1);
    }

    // 8. Unduhan milik ekstensi lain tidak boleh dicegat (loop tanpa akhir).
    {
        const { calls, listeners } = makeEnv();
        listeners.created(download({ byExtensionId: "ekstensi-lain" }));
        await sleep(30);
        check("byExtensionId dilewati", calls.length, 0);
    }

    // 9. Berkas kecil yang selesai sebelum sempat ditahan.
    {
        const { calls, listeners } = makeEnv({ state: "complete" });
        listeners.created(download());
        await sleep(30);
        check("unduhan sudah selesai: tidak disentuh", calls.length, 0);
    }

    // 10. Cancel gagal → entri browser dibiarkan (masih bisa dilihat user).
    {
        const { calls, listeners } = makeEnv({ cancelFails: true });
        listeners.created(download({ id: 12 }));
        await sleep(40);
        check("cancel gagal: entri browser tidak dihapus",
            calls.map((c) => c[0]), ["pause", "native", "cancel"]);
    }

    // 11. Klik kanan: referer non-http dibuang, cookie diteruskan.
    {
        const { calls, listeners } = makeEnv({ cookies: [{ name: "sess", value: "abc" }] });
        listeners.menu({
            menuItemId: "dlm-download",
            linkUrl: "https://a.test/f.zip",
            pageUrl: "about:blank",
        });
        await sleep(30);
        check("klik kanan: referer about:blank dibuang, cookie ikut",
            calls.find((c) => c[0] === "native")[1],
            { url: "https://a.test/f.zip", cookie: "sess=abc" });
    }

    // 12. Cookie > 32 KB (selaras MAX_COOKIE_LEN di src/download.rs) dibuang,
    //     URL tetap dikirim — header raksasa tidak boleh menggagalkan unduhan.
    {
        const { calls, listeners } = makeEnv({
            cookies: [{ name: "s", value: "x".repeat(40000) }],
        });
        listeners.menu({
            menuItemId: "dlm-download",
            linkUrl: "https://a.test/f.zip",
            pageUrl: "https://a.test/",
        });
        await sleep(30);
        check("cookie raksasa dibuang, URL tetap terkirim",
            calls.find((c) => c[0] === "native")[1],
            { url: "https://a.test/f.zip", referer: "https://a.test/" });
    }

    // 12b. Cookie UTF-8 multibyte (<= 32768 karakter JS tapi > 32768 byte UTF-8)
    //      tetap dibuang agar konsisten dengan MAX_COOKIE_LEN di Rust & host.
    {
        const { calls, listeners } = makeEnv({
            cookies: [{ name: "s", value: "é".repeat(20000) }],
        });
        listeners.menu({
            menuItemId: "dlm-download",
            linkUrl: "https://a.test/utf8.zip",
            pageUrl: "https://a.test/",
        });
        await sleep(30);
        check("cookie UTF-8 multibyte > 32 KB byte dibuang",
            calls.find((c) => c[0] === "native")[1],
            { url: "https://a.test/utf8.zip", referer: "https://a.test/" });
    }

    // 12c. Referer dengan karakter kontrol dibuang oleh isHttpUrl().
    {
        const { calls, listeners } = makeEnv();
        listeners.menu({
            menuItemId: "dlm-download",
            linkUrl: "https://a.test/ctrl.zip",
            pageUrl: "https://a.test/ok\r\nInjected: 1",
        });
        await sleep(30);
        check("referer dengan CR/LF dibuang ekstensi",
            calls.find((c) => c[0] === "native")[1],
            { url: "https://a.test/ctrl.zip" });
    }

    // 12d. URL non-http(s) atau berisi CR/LF ditolak sendToDLM tanpa memanggil
    //      cookies.getAll atau native host.
    {
        const { calls, listeners } = makeEnv();
        listeners.menu({
            menuItemId: "dlm-download",
            linkUrl: "https://a.test/bad\r\nInjected",
            pageUrl: "https://a.test/",
        });
        await sleep(30);
        check("URL dengan CR/LF ditolak tanpa kirim ke native host",
            calls.filter((c) => c[0] === "native").length,
            0);
        check("URL dengan CR/LF tidak membaca cookie",
            calls.filter((c) => c[0] === "cookies").length,
            0);
    }

    // 13. Pesan dlm-video dari panel (sender chrome-extension://): referer
    //     halaman dari payload dipertahankan, filename_hint + max_bandwidth ikut.
    {
        const { calls, listeners } = makeEnv();
        let ack = null;
        listeners.message(
            {
                type: "dlm-video",
                url: "https://cdn.test/v/master.m3u8",
                referer: "https://situs.test/nonton",
                filename_hint: "Judul Video",
                max_bandwidth: 1500000,
            },
            { url: "chrome-extension://uji/popup.html" },
            (res) => { ack = res; }
        );
        await sleep(30);
        check("dlm-video dari panel: sendResponse({ ok: true })", ack, { ok: true });
        check("dlm-video dari panel: referer halaman + hint + batas bitrate diteruskan",
            calls.find((c) => c[0] === "native")[1],
            {
                url: "https://cdn.test/v/master.m3u8",
                referer: "https://situs.test/nonton",
                filename_hint: "Judul Video",
                max_bandwidth: 1500000,
            });
    }

    // 14. Pesan dlm-video dari content script di iframe: sender.url menang atas
    //     message.referer (browser lebih tepercaya daripada halaman).
    {
        const { calls, listeners } = makeEnv();
        listeners.message(
            {
                type: "dlm-video",
                url: "https://cdn.test/clip.mp4",
                referer: "https://palsu.test/",
                filename_hint: "Klip",
            },
            { url: "https://player.test/embed/123" },
            () => {}
        );
        await sleep(30);
        check("dlm-video dari content script: sender.url menang sebagai referer",
            calls.find((c) => c[0] === "native")[1],
            {
                url: "https://cdn.test/clip.mp4",
                referer: "https://player.test/embed/123",
                filename_hint: "Klip",
            });
    }

    // 15. Browser User-Agent ikut diteruskan bila valid, dibuang bila cacat.
    {
        const ua = "Mozilla/5.0 (X11; Linux x86_64) Gecko/20100101 Firefox/135.0";
        const { calls, listeners } = makeEnv({ navigator: { userAgent: ua } });
        listeners.menu({
            menuItemId: "dlm-download",
            linkUrl: "https://cdn.test/file.iso",
            pageUrl: "https://situs.test/dl",
        });
        await sleep(30);
        check("user_agent browser sah dikirim ke native host",
            calls.find((c) => c[0] === "native")[1],
            {
                url: "https://cdn.test/file.iso",
                referer: "https://situs.test/dl",
                user_agent: ua,
            });
    }
    {
        const { calls, listeners } = makeEnv({ navigator: { userAgent: "Mozilla/5.0\r\nEvil: 1" } });
        listeners.menu({
            menuItemId: "dlm-download",
            linkUrl: "https://cdn.test/file2.iso",
        });
        await sleep(30);
        check("user_agent dengan CR/LF dibuang dari pesan",
            calls.find((c) => c[0] === "native")[1],
            { url: "https://cdn.test/file2.iso" });
    }
    {
        const { calls, listeners } = makeEnv({ navigator: { userAgent: "A".repeat(513) } });
        listeners.menu({
            menuItemId: "dlm-download",
            linkUrl: "https://cdn.test/file3.iso",
        });
        await sleep(30);
        check("user_agent melebihi 512 byte dibuang dari pesan",
            calls.find((c) => c[0] === "native")[1],
            { url: "https://cdn.test/file3.iso" });
    }

    console.log(fails === 0 ? "\nSEMUA LULUS" : `\n${fails} GAGAL`);
    process.exit(fails ? 1 : 0);
})();
