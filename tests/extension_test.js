#!/usr/bin/env node
// Uji perilaku takeover di browser/extension/background.js.
//
// Ekstensi dimuat ke dalam `vm` dengan objek `chrome` tiruan, lalu skenario
// yang paling berbahaya diuji satu per satu: urutan pause→kirim→cancel,
// fallback saat DLM mati (unduhan TIDAK boleh hilang), filter skema, dan
// deduplikasi id. Ini bagian kode yang paling tidak bisa dijaga oleh `cargo
// test`, karena tidak ada compiler yang menjalankannya.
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

    const chrome = {
        runtime: {
            lastError: undefined,
            sendNativeMessage(_host, msg, cb) {
                calls.push(["native", msg]);
                respond(msg, cb, chrome);
            },
            getURL: (p) => "chrome-extension://uji/" + p,
            onInstalled: { addListener() {} },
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

    const context = { chrome, console, setTimeout, clearTimeout, URL, Promise, Set, Object };
    context.globalThis = context;
    vm.createContext(context);
    vm.runInContext(fs.readFileSync(BACKGROUND, "utf8"), context, { filename: BACKGROUND });
    return { calls, listeners, store };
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
            { url: "https://contoh.test/berkas.iso", referer: "https://contoh.test/halaman" });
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
        const { calls, listeners } = makeEnv({ respond: () => {} });
        listeners.created(download({ id: 9 }));
        await sleep(1700);
        check("host diam: resume setelah timeout",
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

    // 6. Manifest streaming (HLS/DASH) butuh parser segmen; jangan diteruskan.
    {
        const { calls, listeners } = makeEnv();
        listeners.created(download({ id: 4, url: "https://cdn.test/v/master.m3u8?token=a" }));
        await sleep(30);
        check(".m3u8 dilewati", calls.length, 0);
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

    console.log(fails === 0 ? "\nSEMUA LULUS" : `\n${fails} GAGAL`);
    process.exit(fails ? 1 : 0);
})();
