#!/usr/bin/env node
// Uji logika browser/extension/sniffer.js — pengendus stream HLS/DASH (Fase 2).
//
// Kenapa berkas uji ini terpisah dari tests/extension_logic_test.js: yang diuji
// di sana adalah aturan pengiriman (batas byte nama berkas, karakter kontrol),
// sedangkan yang di sini adalah aturan PENGENALAN. Keduanya punya stub chrome
// yang berbeda kebutuhan — sniffer.js punya state dan memanggil fetch, jadi
// stubnya harus berperilaku, bukan sekadar menelan panggilan.
//
// Yang dijaga di sini, dan yang rusak tanpa terlihat kalau tidak diuji:
//
//   1. Klasifikasi tidak boleh menebak dari ekstensi URL saja. `.ts` adalah
//      ekstensi TypeScript juga, dan `application/dash+xml` mengandung "xml"
//      — dua arah kesalahan yang saling meniadakan kalau tidak dipisahkan.
//   2. Parser playlist harus membedakan master (daftar kualitas) dari media
//      playlist (daftar segmen), karena hanya yang kedua yang punya titik
//      selesai. Salah baca berarti melaporkan "VOD 0 segmen" untuk live.
//   3. Deteksi tidak boleh mencatat dirinya sendiri: fetch manifest yang
//      dilakukan ekstensi muncul lagi sebagai respons webRequest dengan
//      tabId -1.
//   4. State tidak boleh tumbuh tanpa batas (tab live semalaman = ribuan
//      segmen) dan TIDAK BOLEH menyentuh chrome.storage.local — jejak
//      tontonan user di disk setara dengan menyimpan cookie ke disk, yang
//      sudah ditolak repo ini.
//
// Bagian terakhir menguji popup.js berpasangan dengan sniffer.js: panel
// merender ringkasan manifest dari sini, jadi kalau nama field-nya bergeser,
// yang tampil ke user ikut salah ("VOD" untuk stream live, DRM tidak
// diperingatkan) tanpa ada satu pun berkas yang gagal dimuat.
//
// Dijalankan CI (job "Browser integration") dan bisa dijalankan lokal:
//     node tests/sniffer_logic_test.js

"use strict";

const fs = require("fs");
const path = require("path");
const vm = require("vm");

const REPO = path.dirname(__dirname);
const SNIFFER = path.join(REPO, "browser", "extension", "sniffer.js");
const SOURCE = fs.readFileSync(SNIFFER, "utf8");
const POPUP = path.join(REPO, "browser", "extension", "popup.js");
const POPUP_SOURCE = fs.readFileSync(POPUP, "utf8");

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

function checkTrue(name, condition) {
    check(name, Boolean(condition), true);
}

// Satu putaran macrotask: seluruh microtask yang tertunda (janji fetch,
// readBodyLimited, rehydrate) selesai sebelum assertions dijalankan.
const settle = () => new Promise((resolve) => setImmediate(resolve));

// ─────────────────────────────────────────────────────────────────────────
//  Stub chrome yang berperilaku
// ─────────────────────────────────────────────────────────────────────────
//
// Bukan Proxy serba-bisa seperti di extension_logic_test.js: sniffer.js
// mendaftar listener saat dimuat, membaca storage.session, dan memanggil
// fetch. Semua itu harus bisa diamati, jadi setiap bagian stub menyimpan
// apa yang diterimanya.

function loadSniffer(options) {
    const opts = options || {};
    const harness = {
        listeners: { response: null, filter: null, extra: null, message: [], removed: null, activated: null, changed: null },
        badge: [],
        session: new Map(),
        sync: new Map(),
        localCalls: [],
        fetches: [],
        timers: [],
        cancels: 0,
        tabUrl: opts.tabUrl === undefined ? "https://situs.test/halaman" : opts.tabUrl
    };
    if (opts.session) {
        harness.session.set("dlmStreams", opts.session);
    }

    const chrome = {
        runtime: {
            lastError: null,
            onMessage: {
                addListener(fn) {
                    harness.listeners.message.push(fn);
                }
            }
        },
        webRequest: {
            onResponseStarted: {
                addListener(fn, filter, extra) {
                    harness.listeners.response = fn;
                    harness.listeners.filter = filter;
                    harness.listeners.extra = extra;
                }
            }
        },
        tabs: {
            onRemoved: {
                addListener(fn) {
                    harness.listeners.removed = fn;
                }
            },
            onActivated: {
                addListener(fn) {
                    harness.listeners.activated = fn;
                }
            },
            query(query, callback) {
                callback([{ id: 7, url: harness.tabUrl }]);
            },
            get(tabId, callback) {
                callback({ id: tabId, url: harness.tabUrl });
            }
        },
        action: {
            setBadgeText(arg) {
                harness.badge.push(arg);
            },
            setBadgeBackgroundColor() {}
        },
        storage: {
            session: {
                get(key, callback) {
                    const out = {};
                    out[key] = harness.session.get(key);
                    // `holdSession` meniru storage yang belum menjawab saat
                    // event pertama tiba di service worker yang baru hidup.
                    if (opts.holdSession) {
                        harness.releaseSession = () => callback(out);
                    } else {
                        callback(out);
                    }
                },
                set(payload, callback) {
                    for (const key of Object.keys(payload)) {
                        harness.session.set(key, payload[key]);
                    }
                    if (callback) {
                        callback();
                    }
                }
            },
            sync: {
                get(key, callback) {
                    const out = {};
                    out[key] = harness.sync.get(key);
                    callback(out);
                },
                set(payload, callback) {
                    for (const key of Object.keys(payload)) {
                        harness.sync.set(key, payload[key]);
                    }
                    if (callback) {
                        callback();
                    }
                }
            },
            // Sengaja ADA dan dicatat: kalau suatu saat state stream dipindah
            // ke storage.local, jejak tontonan user ikut tertulis ke disk dan
            // assertion di bawah langsung merah.
            local: {
                get() {
                    harness.localCalls.push("get");
                },
                set() {
                    harness.localCalls.push("set");
                },
                remove() {
                    harness.localCalls.push("remove");
                }
            },
            onChanged: {
                addListener(fn) {
                    harness.listeners.changed = fn;
                }
            }
        }
    };

    if (opts.noWebRequest) {
        // Sengaja bisa dimatikan: panel harus tetap bisa menjelaskan kenapa
        // daftarnya kosong walau webRequest tidak tersedia sama sekali.
        delete chrome.webRequest;
    }

    const scripted = opts.fetch || {};
    const fetchImpl = async (url, init) => {
        harness.fetches.push({ url: url, init: init });
        if (opts.fetchError) {
            throw new Error("Failed to fetch");
        }
        if (opts.hang) {
            // Tidak pernah selesai sendiri; hanya signal abort yang
            // menghentikannya — persis manifest yang server-nya menggantung.
            return new Promise((resolve, reject) => {
                const signal = init && init.signal;
                if (signal && typeof signal.addEventListener === "function") {
                    signal.addEventListener("abort", () => {
                        const error = new Error("The operation was aborted");
                        error.name = "AbortError";
                        reject(error);
                    });
                }
            });
        }
        if (scripted.status && scripted.status >= 400) {
            return {
                ok: false,
                status: scripted.status,
                url: url,
                headers: { get: () => null },
                body: null,
                text: async () => ""
            };
        }
        const body = scripted.body === undefined ? "" : scripted.body;
        const headers = new Map();
        for (const name of Object.keys(scripted.headers || {})) {
            headers.set(name.toLowerCase(), String(scripted.headers[name]));
        }
        return {
            ok: true,
            status: 200,
            // URL FINAL sesudah redirect: manifest relatif harus diselesaikan
            // terhadap ini, bukan terhadap URL yang diminta.
            url: scripted.url || url,
            headers: {
                get(name) {
                    return headers.get(String(name).toLowerCase()) || null;
                }
            },
            body: {
                getReader() {
                    const encoder = new TextEncoder();
                    const size = scripted.chunkSize || 4096;
                    const chunks = [];
                    for (let index = 0; index < body.length; index += size) {
                        chunks.push(encoder.encode(body.slice(index, index + size)));
                    }
                    let cursor = 0;
                    return {
                        async read() {
                            if (cursor >= chunks.length) {
                                return { done: true, value: undefined };
                            }
                            return { done: false, value: chunks[cursor++] };
                        },
                        async cancel() {
                            harness.cancels += 1;
                        }
                    };
                }
            },
            text: async () => body
        };
    };

    const sandbox = {
        chrome: chrome,
        URL: URL,
        TextDecoder: TextDecoder,
        TextEncoder: TextEncoder,
        AbortController: AbortController,
        fetch: fetchImpl,
        console: { log() {}, warn() {}, error() {} },
        // Timer tidak dijalankan sendiri: tes memutuskan kapan flush terjadi,
        // supaya debounce-nya bisa diamati (satu timer, bukan satu per segmen).
        setTimeout(fn) {
            harness.timers.push(fn);
            return harness.timers.length;
        },
        clearTimeout() {}
    };
    vm.createContext(sandbox);
    vm.runInContext(SOURCE + "\n;var __sniffer = DlmSniffer;", sandbox);
    harness.sniffer = sandbox.__sniffer;
    harness.runTimers = () => {
        const due = harness.timers.splice(0, harness.timers.length);
        for (const fn of due) {
            fn();
        }
    };
    harness.respond = (details) => harness.listeners.response(details);
    harness.message = (payload) =>
        new Promise((resolve) => {
            harness.listeners.message[0](payload, {}, resolve);
        });
    return harness;
}

// popup.js merender keluaran sniffer, jadi keduanya diuji berpasangan di sini:
// kalau nama field pada ringkasan manifest berubah, panel harus ikut berubah,
// dan pergeseran itu hanya ketahuan kalau keduanya diperiksa bersama. Panel
// sendiri butuh DOM, tapi fungsi yang mengubah data jadi kalimat tidak —
// justru fungsi itulah yang menentukan apa yang user percayai.
function loadPopup() {
    const documentStub = {
        addEventListener() {},
        createElement() {
            return {};
        },
        getElementById() {
            return null;
        },
        body: { appendChild() {}, removeChild() {} }
    };
    // Pesan yang dikirim panel direkam, bukan dibalas: yang diuji adalah isi
    // payload-nya (kontrak dengan background.js dan src/server.rs), dan
    // memanggil callback-nya hanya akan menyentuh DOM yang tidak ada di sini.
    const sent = [];
    const sandbox = {
        chrome: {
            runtime: {
                sendMessage(message) {
                    sent.push(message);
                }
            }
        },
        document: documentStub,
        navigator: {},
        URL: URL,
        console: { log() {}, warn() {}, error() {} }
    };
    vm.createContext(sandbox);
    vm.runInContext(
        POPUP_SOURCE +
            "\n;var __popup = { normalizeSettings, formatDuration, formatBandwidth, " +
            "kindLabel, kindClass, canSend, countKind, MAX_SENDABLE_FILES, " +
            "isDownloadableHls, activeKeyMethods, unsupportedKeyMethods, " +
            "hintFor, streamLabel, " +
            "manifestSummary, manifestWarning, variantList, qualityOptions, " +
            "qualityLabel, ceilingFor, sendUrl };",
        sandbox
    );
    const panel = sandbox.__popup;
    panel.sent = sent;
    return panel;
}

// Ringkasan manifest jadi satu string supaya assertion tidak rapuh terhadap
// urutan baris di tabel.
function rowsToString(rows) {
    return rows.map((row) => row[0] + "=" + row[1]).join(" | ");
}

async function loaded(options) {
    const harness = loadSniffer(options);
    // install() memanggil rehydrate().then(...) saat dimuat; tunggu putaran
    // itu selesai supaya badge awal tidak ikut terhitung di assertion.
    await settle();
    // Badge hasil pemulihan state disimpan terpisah: sebagian tes justru
    // perlu memastikan badge itu benar sesudah service worker hidup kembali.
    harness.initialBadge = harness.badge.slice();
    harness.badge.length = 0;
    return harness;
}

// Bentuk detail webRequest.onResponseStarted yang wajar.
function response(details) {
    return Object.assign(
        {
            url: "https://cdn.test/video/index.m3u8",
            tabId: 7,
            frameId: 0,
            type: "xmlhttprequest",
            initiator: "https://situs.test",
            responseHeaders: [{ name: "Content-Type", value: "application/vnd.apple.mpegurl" }]
        },
        details
    );
}

const MASTER = [
    "#EXTM3U",
    '#EXT-X-STREAM-INF:BANDWIDTH=1280000,AVERAGE-BANDWIDTH=1100000,RESOLUTION=640x360,CODECS="avc1.64001e,mp4a.40.2"',
    "low/index.m3u8",
    "#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\"",
    "/hls/high.m3u8"
].join("\n");

const MEDIA = [
    "#EXTM3U",
    "#EXT-X-VERSION:3",
    "#EXT-X-TARGETDURATION:6",
    "#EXT-X-PLAYLIST-TYPE:VOD",
    "#EXT-X-MAP:URI=\"init.mp4\"",
    "#EXT-X-DISCONTINUITY-SEQUENCE:0",
    "#EXTINF:5.005,",
    "seg-00001.m4s",
    "#EXTINF:4.5,",
    "seg-00002.m4s",
    "#EXT-X-DISCONTINUITY",
    "#EXTINF:3.0,",
    "seg-00003.m4s",
    "#EXT-X-ENDLIST"
].join("\n");

const ENCRYPTED = [
    "#EXTM3U",
    "#EXT-X-TARGETDURATION:10",
    '#EXT-X-KEY:METHOD=SAMPLE-AES,URI="skd://key",KEYFORMAT="com.apple.streamingkeydelivery"',
    "#EXTINF:10,",
    "a.ts",
    "#EXT-X-ENDLIST"
].join("\n");

const MPD = [
    '<?xml version="1.0"?>',
    '<MPD type="dynamic" mediaPresentationDuration="PT1H2M3.5S" minBufferTime="PT2S">',
    "  <Period>",
    "    <AdaptationSet mimeType=\"video/mp4\">",
    '      <Representation id="1" bandwidth="1500000">',
    '        <SegmentTemplate media="v-$Number$.m4s" initialization="init.mp4"/>',
    "      </Representation>",
    '      <Representation id="2" bandwidth="3000000">',
    '        <SegmentTemplate media="v2-$Number$.m4s"/>',
    "      </Representation>",
    "    </AdaptationSet>",
    '    <ContentProtection schemeIdUri="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"/>',
    "  </Period>",
    "</MPD>"
].join("\n");

async function main() {
    // Muat sekali untuk semua tes fungsi murni; state-nya tidak disentuh.
    const pure = (await loaded()).sniffer;
    const { classify, parseAttributes, parsePlaylist, summarizeMpd, parseIsoDuration, headerValue, hostOf, constants } = pure;

    // ═══════════════════════════════════════════
    console.log("\n— classify: Content-Type didahulukan, ekstensi hanya cadangan —");
    // ═══════════════════════════════════════════
    check("manifest HLS dari Content-Type", classify("application/vnd.apple.mpegurl", "https://a.test/x"), "hls");
    check("Content-Type x-mpegURL (huruf besar kecil)", classify("Application/X-MpegURL", "https://a.test/x"), "hls");
    check("manifest HLS dari ekstensi tanpa Content-Type", classify("", "https://a.test/live/index.m3u8"), "hls");
    check("MPD dari Content-Type", classify("application/dash+xml", "https://a.test/x"), "dash");
    check("MPD dari ekstensi", classify("", "https://a.test/manifest.mpd"), "dash");
    check("video mp4", classify("video/mp4", "https://a.test/film.mp4"), "file");
    check("audio saja", classify("audio/mpeg", "https://a.test/lagu.mp3"), "audio");
    check("segmen TS dari Content-Type", classify("video/mp2t", "https://a.test/seg001.ts"), "segment");
    check("segmen fMP4 dari ekstensi", classify("", "https://a.test/seg.m4s"), "segment");
    // Dua urutan yang gampang salah: video/mp2t juga diawali "video/", dan
    // segmen fMP4 dikirim sebagai video/mp4 biasa.
    check("video/mp2t BUKAN berkas utuh", classify("video/mp2t", "https://a.test/seg001.ts"), "segment");
    check("video/mp4 bernama .m4s adalah segmen", classify("video/mp4", "https://a.test/v-0007.m4s"), "segment");
    check("video/iso.segment adalah segmen", classify("video/iso.segment", "https://a.test/7"), "segment");
    check("404 HTML bernama .m4s bukan segmen", classify("text/html", "https://a.test/v.m4s"), null);

    // Dua arah kesalahan yang saling meniadakan kalau penyaringnya salah
    // tempat: `.ts` bukan selalu segmen, dan dash+xml tidak boleh tersaring
    // sebagai "xml".
    check("berkas TypeScript bukan segmen", classify("text/plain", "https://a.test/app.ts"), null);
    check("JavaScript bukan segmen", classify("application/javascript", "https://a.test/app.ts"), null);
    check("HTML bukan video walau URL-nya .mp4", classify("text/html; charset=utf-8", "https://a.test/film.mp4"), null);
    check("JSON bukan media", classify("application/json", "https://a.test/data"), null);
    check("URL tak dikenal tanpa Content-Type", classify("", "https://a.test/api/v1/status"), null);
    check("Content-Type bukan string", classify(undefined, "https://a.test/x"), null);
    check("URL rusak tidak melempar", classify("video/mp4", "bukan-url"), "file");

    // ═══════════════════════════════════════════
    console.log("\n— parseAttributes: nilai dikutip boleh mengandung koma —");
    // ═══════════════════════════════════════════
    const attrs = parseAttributes('BANDWIDTH=1280000,RESOLUTION=640x360,CODECS="avc1.64001e,mp4a.40.2"');
    check("BANDWIDTH terbaca", attrs.BANDWIDTH, "1280000");
    check("RESOLUTION terbaca", attrs.RESOLUTION, "640x360");
    check("CODECS utuh walau ada koma di dalamnya", attrs.CODECS, "avc1.64001e,mp4a.40.2");
    // Pembanding: split(",") polos memotong CODECS jadi dua bagian.
    check("split koma polos memang merusak CODECS", 'CODECS="avc1,mp4a"'.split(",").length, 2);
    check("nama dinormalkan ke huruf besar", parseAttributes("bandwidth=1").BANDWIDTH, "1");
    check("kutipan tak tertutup tidak melempar", parseAttributes('A="b').A, undefined);

    // ═══════════════════════════════════════════
    console.log("\n— parsePlaylist: master vs media —");
    // ═══════════════════════════════════════════
    const master = parsePlaylist(MASTER, "https://cdn.test/hls/master.m3u8");
    check("master dikenali", master.isMaster, true);
    check("master sah", master.valid, true);
    check("dua kualitas", master.variants.length, 2);
    check("bandwidth variant pertama", master.variants[0].bandwidth, 1280000);
    check("average-bandwidth variant pertama", master.variants[0].averageBandwidth, 1100000);
    check("resolusi variant kedua", master.variants[1].resolution, "1920x1080");
    check("master tidak punya segmen", master.segmentCount, 0);
    // URI relatif di dalam master harus jadi absolut supaya bisa dibandingkan
    // dengan URL yang terlihat di webRequest.
    check("URI relatif diselesaikan ke lokasi master", master.variants[0].url, "https://cdn.test/hls/low/index.m3u8");
    check("URI absolut-root dihormati", master.variants[1].url, "https://cdn.test/hls/high.m3u8");

    const media = parsePlaylist(MEDIA, "https://cdn.test/hls/vod/index.m3u8");
    check("media playlist bukan master", media.isMaster, false);
    check("tiga segmen", media.segmentCount, 3);
    check("total durasi dijumlah", media.totalDuration, 12.505);
    check("target duration", media.targetDuration, 6);
    check("playlist type", media.playlistType, "VOD");
    check("EXT-X-ENDLIST terdeteksi", media.ended, true);
    check("EXT-X-MAP → fMP4", media.hasInitSegment, true);
    // EXT-X-DISCONTINUITY-SEQUENCE harus TIDAK ikut terhitung sebagai
    // EXT-X-DISCONTINUITY; tag dipisah pada titik dua, bukan startsWith.
    check("discontinuity dihitung sekali", media.discontinuities, 1);

    const live = parsePlaylist("#EXTM3U\n#EXTINF:2,\na.ts\n", "https://cdn.test/live/i.m3u8");
    check("live tanpa ENDLIST", live.ended, false);
    check("live tetap sah", live.valid, true);

    const encrypted = parsePlaylist(ENCRYPTED, "https://cdn.test/e/i.m3u8");
    check("metode kunci terbaca", encrypted.keyMethods.join(","), "SAMPLE-AES");
    const keyed = parsePlaylist('#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI="k"\n#EXTINF:1,\na.ts\n', "https://cdn.test/");
    check("AES-128 terbaca", keyed.keyMethods.join(","), "AES-128");
    const plain = parsePlaylist("#EXTM3U\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:1,\na.ts\n", "https://cdn.test/");
    check("METHOD=NONE tidak dicatat sebagai enkripsi", plain.keyMethods.length, 0);

    const invalid = parsePlaylist("<html><body>404</body></html>", "https://cdn.test/x.m3u8");
    check("HTML tidak diakui sebagai playlist", invalid.valid, false);
    checkTrue("kesalahannya dijelaskan", typeof invalid.error === "string" && invalid.error.length > 0);
    check("playlist kosong tetap tidak sah", parsePlaylist("", "https://cdn.test/").valid, false);

    // Batas jumlah variant: master playlist situs besar bisa memuat puluhan
    // baris, dan state ini ikut disimpan ke storage.session.
    const huge = ["#EXTM3U"];
    for (let index = 0; index < 60; index += 1) {
        huge.push("#EXT-X-STREAM-INF:BANDWIDTH=" + (index + 1) * 1000);
        huge.push("v" + index + ".m3u8");
    }
    check("jumlah variant dibatasi", parsePlaylist(huge.join("\n"), "https://cdn.test/").variants.length, constants.MAX_VARIANTS);
    checkTrue("batas variant memang lebih kecil dari 60", constants.MAX_VARIANTS < 60);

    // ═══════════════════════════════════════════
    console.log("\n— summarizeMpd + parseIsoDuration —");
    // ═══════════════════════════════════════════
    const mpd = summarizeMpd(MPD);
    check("MPD sah", mpd.valid, true);
    check("MPD live (type=dynamic)", mpd.type, "dynamic");
    check("dua representation", mpd.representations, 2);
    check("SegmentTemplate ada", mpd.segmentTemplate, true);
    check("template bernomor", mpd.numberedTemplate, true);
    check("satu ContentProtection", mpd.contentProtections, 1);
    check("durasi MPD", mpd.durationSecs, 3723.5);
    check("minBufferTime", mpd.minBufferTime, "PT2S");

    const staticMpd = summarizeMpd('<MPD type="static"><Representation id="1"/></MPD>');
    check("MPD static", staticMpd.type, "static");
    check("MPD tanpa type dianggap static", summarizeMpd("<MPD></MPD>").type, "static");
    check("bukan MPD", summarizeMpd("#EXTM3U\n").valid, false);
    check(
        "atribut MPD terikat batas spasi (fooType tidak menipu type)",
        summarizeMpd('<MPD fooType="dynamic" mediaPresentationDuration="PT10S"></MPD>').type,
        "static"
    );
    checkTrue("bukan MPD punya pesan kesalahan", summarizeMpd("x").error !== null);

    check("PT1H2M3.5S", parseIsoDuration("PT1H2M3.5S"), 3723.5);
    check("PT30S", parseIsoDuration("PT30S"), 30);
    check("P1DT1H", parseIsoDuration("P1DT1H"), 90000);
    check("durasi tak terbaca jadi 0", parseIsoDuration("sebentar"), 0);
    check("string kosong jadi 0", parseIsoDuration(""), 0);
    check("bukan string jadi 0", parseIsoDuration(null), 0);

    // ═══════════════════════════════════════════
    console.log("\n— headerValue + hostOf —");
    // ═══════════════════════════════════════════
    check("header case-insensitive", headerValue([{ name: "Content-Type", value: "video/mp4" }], "content-type"), "video/mp4");
    check("header tidak ada", headerValue([{ name: "X-A", value: "1" }], "content-type"), "");
    check("headers bukan array", headerValue(undefined, "content-type"), "");
    check("hostOf normal", hostOf("https://Sub.Contoh.test:8080/a?b"), "sub.contoh.test");
    check("hostOf URL rusak", hostOf("bukan url"), "");

    // ═══════════════════════════════════════════
    console.log("\n— pemasangan listener —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded();
        checkTrue("listener webRequest terdaftar", typeof harness.listeners.response === "function");
        check("filter URL-nya <all_urls>", harness.listeners.filter.urls.join(","), "<all_urls>");
        check("jenis yang diamati", harness.listeners.filter.types.join(","), constants.OBSERVED_TYPES.join(","));
        check("header respons diminta", harness.listeners.extra.join(","), "responseHeaders");
        checkTrue("listener pesan terdaftar", harness.listeners.message.length === 1);
        checkTrue("tab dihapus saat ditutup", typeof harness.listeners.removed === "function");
        checkTrue("storage.onChanged didengar", typeof harness.listeners.changed === "function");
        check("kunci storage.session", constants.SESSION_KEY, "dlmStreams");
        check("kunci pengaturan sama dengan content.js", constants.SETTINGS_KEY, "dlmVideoSettings");
    }

    // ═══════════════════════════════════════════
    console.log("\n— penyaringan request —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded();
        const tabs = harness.sniffer._internals.tabs;

        // Request dari ekstensi sendiri (fetch manifest) muncul lagi di
        // webRequest dengan tabId -1. Kalau ikut dicatat, pemeriksaan kita
        // sendiri tampil sebagai "stream terdeteksi" dan badge-nya menipu.
        harness.respond(response({ tabId: -1 }));
        check("tabId -1 diabaikan", tabs.size, 0);

        harness.respond(response({ initiator: "chrome-extension://abcdefghijklmnop/popup.html" }));
        harness.respond(response({ initiator: "moz-extension://1234-5678/popup.html" }));
        check("initiator dari ekstensi diabaikan", tabs.size, 0);

        harness.respond(response({ url: "data:video/mp4;base64,AAAA" }));
        harness.respond(response({ url: "blob:https://situs.test/uuid" }));
        check("hanya http(s) yang dicatat", tabs.size, 0);

        harness.respond(response({ url: "https://situs.test/app.ts", responseHeaders: [{ name: "Content-Type", value: "application/javascript" }] }));
        check("berkas non-media tidak dicatat", tabs.size, 0);

        harness.respond(response({ tabId: 9, url: "https://cdn.test/film.mp4", responseHeaders: [{ name: "Content-Type", value: "video/mp4" }] }));
        check("video berkas langsung dicatat", tabs.size, 1);
        check("jenisnya file", tabs.get(9).streams.get("https://cdn.test/film.mp4").kind, "file");

        harness.respond(response({ tabId: 9, url: "https://cdn.test/film.mp4", responseHeaders: [{ name: "Content-Type", value: "video/mp4" }] }));
        check("URL yang sama tidak diduplikasi", tabs.get(9).streams.size, 1);
        check("tapi hitungannya bertambah", tabs.get(9).streams.get("https://cdn.test/film.mp4").hits, 2);
    }

    // ═══════════════════════════════════════════
    console.log("\n— badge: hanya saat jumlah stream berubah —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded();
        harness.respond(response());
        check("badge diisi saat stream pertama ditemukan", harness.badge.length, 1);
        check("badge menyebut tabnya", harness.badge[0].tabId, 7);
        check("badge berisi jumlahnya", harness.badge[0].text, "1");

        // Satu film bisa berisi ribuan segmen. Memperbarui badge untuk tiap
        // segmen tidak mengubah apa pun yang terlihat, jadi tidak dilakukan.
        for (let index = 0; index < 50; index += 1) {
            harness.respond(
                response({
                    url: "https://cdn.test/video/seg-" + index + ".ts",
                    type: "xmlhttprequest",
                    responseHeaders: [{ name: "Content-Type", value: "video/mp2t" }]
                })
            );
        }
        check("50 segmen tidak menyentuh badge", harness.badge.length, 1);
        check("segmen tetap dihitung", harness.sniffer._internals.tabs.get(7).segments, 50);
        check("stream tetap satu", harness.sniffer._internals.tabs.get(7).streams.size, 1);

        harness.respond(response({ url: "https://cdn.test/video/alt.m3u8" }));
        check("stream kedua memperbarui badge", harness.badge.length, 2);
        check("badge sekarang 2", harness.badge[1].text, "2");
    }

    // ═══════════════════════════════════════════
    console.log("\n— navigasi utama membersihkan state tab —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded();
        harness.respond(response());
        harness.respond(response({ url: "https://cdn.test/video/seg-1.ts", responseHeaders: [{ name: "Content-Type", value: "video/mp2t" }] }));
        const before = harness.sniffer._internals.tabs.get(7);
        checkTrue("ada state sebelum navigasi", before.streams.size === 1 && before.segments === 1);

        harness.respond(response({ url: "https://situs.test/halaman-lain", type: "main_frame", responseHeaders: [{ name: "Content-Type", value: "text/html" }] }));
        const after = harness.sniffer._internals.tabs.get(7);
        check("stream halaman lama dibuang", after.streams.size, 0);
        check("hitung segmen direset", after.segments, 0);
        check("badge dikosongkan", harness.badge[harness.badge.length - 1].text, "");

        // Navigasi di tab yang belum punya state tidak perlu menulis badge.
        const badgeCount = harness.badge.length;
        harness.respond(response({ tabId: 21, url: "https://lain.test/", type: "main_frame", responseHeaders: [] }));
        check("main_frame tab kosong tidak mengubah badge", harness.badge.length, badgeCount);
    }

    // ═══════════════════════════════════════════
    console.log("\n— pengaturan: matikan global dan per situs —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded();
        const tabs = harness.sniffer._internals.tabs;

        harness.sniffer._internals.applySettings({ enabled: false, disabledSites: [] });
        harness.respond(response());
        check("deteksi mati → tidak ada state", tabs.size, 0);

        harness.sniffer._internals.applySettings({ enabled: true, disabledSites: ["Situs.TEST"] });
        check("nama situs dinormalkan", harness.sniffer._internals.settings.disabledSites.join(","), "situs.test");
        harness.respond(response());
        check("situs dikecualikan → tidak dicatat", tabs.size, 0);

        // Subdomain ikut dikecualikan, tapi domain lain yang kebetulan
        // berakhiran sama tidak boleh ikut.
        harness.respond(response({ initiator: "https://player.situs.test/embed/1" }));
        check("subdomain ikut dikecualikan", tabs.size, 0);
        harness.respond(response({ initiator: "https://bukansitus.test/x" }));
        check("domain yang kebetulan mirip TIDAK dikecualikan", tabs.size, 1);

        harness.sniffer._internals.applySettings({ enabled: true, disabledSites: [".contoh.test/"] });
        check("titik dan path di ujung dibuang", harness.sniffer._internals.settings.disabledSites.join(","), "contoh.test");
        harness.sniffer._internals.applySettings({ enabled: true, disabledSites: [42, null, "", "  "] });
        check("entri bukan string dibuang", harness.sniffer._internals.settings.disabledSites.length, 0);
        harness.sniffer._internals.applySettings(null);
        check("applySettings(null) tidak melempar", harness.sniffer._internals.settings.enabled, true);

        // Asal request yang tidak diketahui: jangan menebak. Deteksi bersifat
        // pasif, jadi gagal terbuka lebih kecil risikonya daripada melewatkan
        // stream yang sah.
        harness.sniffer._internals.applySettings({ enabled: true, disabledSites: ["situs.test"] });
        harness.respond(response({ initiator: "", tabId: 31 }));
        check("initiator kosong tetap dicatat", tabs.get(31).streams.size, 1);
    }

    // ═══════════════════════════════════════════
    console.log("\n— batas state —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded();
        const tabs = harness.sniffer._internals.tabs;
        const limit = constants.MAX_STREAMS_PER_TAB;

        for (let index = 0; index < limit + 5; index += 1) {
            harness.respond(
                response({
                    url: "https://cdn.test/film-" + index + ".mp4",
                    responseHeaders: [{ name: "Content-Type", value: "video/mp4" }]
                })
            );
        }
        check("jumlah stream per tab dibatasi", tabs.get(7).streams.size, limit);
        check("yang paling lama tidak terlihat dibuang", tabs.get(7).streams.has("https://cdn.test/film-0.mp4"), false);
        check("yang baru tetap ada", tabs.get(7).streams.has("https://cdn.test/film-" + (limit + 4) + ".mp4"), true);

        // Tab live semalaman: tanpa batas, memori tumbuh terus.
        for (let tabId = 100; tabId < 100 + constants.MAX_TABS + 3; tabId += 1) {
            harness.respond(
                response({
                    tabId: tabId,
                    url: "https://cdn.test/t" + tabId + ".mp4",
                    responseHeaders: [{ name: "Content-Type", value: "video/mp4" }]
                })
            );
        }
        check("jumlah tab dibatasi", tabs.size, constants.MAX_TABS);
        check("tab tertua dibuang", tabs.has(7), false);
    }

    // ═══════════════════════════════════════════
    console.log("\n— membaca manifest —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded({
            fetch: { body: MASTER, url: "https://cdn.test/hls/master.m3u8?token=abc" }
        });
        harness.respond(response({ url: "https://cdn.test/hls/master.m3u8" }));
        await settle();

        check("manifest diminta sekali", harness.fetches.length, 1);
        check("cookie origin ikut dikirim", harness.fetches[0].init.credentials, "include");
        const item = harness.sniffer._internals.tabs.get(7).streams.get("https://cdn.test/hls/master.m3u8");
        checkTrue("ringkasan manifest tersimpan", item.manifest !== null);
        check("dikenali sebagai master", item.manifest.isMaster, true);
        check("jumlah kualitas", item.manifest.variants.length, 2);
        // Redirect: URI relatif diselesaikan terhadap URL FINAL, jadi
        // query token tidak ikut menempel di path variant.
        check("URI relatif ikut URL final", item.manifest.variants[0].url, "https://cdn.test/hls/low/index.m3u8");
    }
    {
        const harness = await loaded({ fetch: { body: MEDIA, chunkSize: 7 } });
        harness.respond(response({ url: "https://cdn.test/hls/vod/index.m3u8" }));
        await settle();
        const item = harness.sniffer._internals.tabs.get(7).streams.get("https://cdn.test/hls/vod/index.m3u8");
        check("body dibaca berpotong-potong", item.manifest.segmentCount, 3);
        check("durasi tetap utuh", item.manifest.totalDuration, 12.505);
        check("VOD terdeteksi", item.manifest.ended, true);
    }
    {
        const harness = await loaded({ fetch: { body: MPD } });
        harness.respond(response({ url: "https://cdn.test/dash/manifest.mpd", responseHeaders: [{ name: "Content-Type", value: "application/dash+xml" }] }));
        await settle();
        const item = harness.sniffer._internals.tabs.get(7).streams.get("https://cdn.test/dash/manifest.mpd");
        check("MPD diringkas", item.manifest.representations, 2);
        check("ContentProtection terbaca", item.manifest.contentProtections, 1);
    }
    {
        const harness = await loaded({ fetch: { status: 403 } });
        harness.respond(response({ url: "https://cdn.test/private/index.m3u8" }));
        await settle();
        const item = harness.sniffer._internals.tabs.get(7).streams.get("https://cdn.test/private/index.m3u8");
        check("HTTP error dilaporkan apa adanya", item.manifest.error, "HTTP 403");
    }
    {
        // Batas ukuran dijaga SEBELUM body selesai dibaca, bukan sesudahnya:
        // satu URL nakal tidak boleh memaksa alokasi tak terbatas.
        const harness = await loaded({
            fetch: { body: "#EXTM3U\n", headers: { "Content-Length": String(constants.MAX_MANIFEST_BYTES + 1) } }
        });
        harness.respond(response({ url: "https://cdn.test/besar.m3u8" }));
        await settle();
        const item = harness.sniffer._internals.tabs.get(7).streams.get("https://cdn.test/besar.m3u8");
        checkTrue("manifest kebesaran ditolak", /terlalu besar/.test(item.manifest.error || ""));
        check("body tidak dibaca sama sekali", harness.cancels, 0);

        // Tanpa Content-Length batasnya baru ketahuan di tengah body. Ringkasan
        // dari potongannya menyebut durasi dan jumlah segmen yang salah.
        const panjang = "#EXTM3U\n" + "#EXTINF:6,\ns.ts\n".repeat(constants.MAX_MANIFEST_BYTES / 16);
        const alir = await loaded({ fetch: { body: panjang } });
        alir.respond(response({ url: "https://cdn.test/alir.m3u8" }));
        await settle();
        const potong = alir.sniffer._internals.tabs.get(7).streams.get("https://cdn.test/alir.m3u8");
        checkTrue("manifest tanpa panjang tidak dipotong diam-diam", /terlalu besar/.test(potong.manifest.error || ""));
    }
    {
        // fetch yang gagal (jaringan putus, DNS mati) tidak boleh mematikan
        // deteksi: stream tetap tercatat, hanya ringkasannya yang kosong.
        const harness = await loaded({ fetchError: true });
        harness.respond(response({ url: "https://cdn.test/gagal.m3u8" }));
        await settle();
        const item = harness.sniffer._internals.tabs.get(7).streams.get("https://cdn.test/gagal.m3u8");
        checkTrue("stream tetap tercatat walau fetch gagal", item !== undefined);
        checkTrue("kesalahan fetch dilaporkan", typeof item.manifest.error === "string" && item.manifest.error.length > 0);
        checkTrue("pesan kesalahannya dipotong", item.manifest.error.length <= 160);

        // Server yang menggantung: pembacaan manifest dibatasi waktu, kalau
        // tidak satu URL lambat menahan janji itu selamanya.
        const lambat = await loaded({ hang: true });
        lambat.respond(response({ url: "https://cdn.test/lambat.m3u8" }));
        await settle();
        check("fetch dipanggil tapi belum selesai", lambat.fetches.length, 1);
        lambat.runTimers();
        await settle();
        const lambatItem = lambat.sniffer._internals.tabs.get(7).streams.get("https://cdn.test/lambat.m3u8");
        check("waktu habis dilaporkan", lambatItem.manifest.error, "waktu membaca manifest habis");
    }

    // ═══════════════════════════════════════════
    console.log("\n— persistensi: session boleh, disk tidak —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded({ fetch: { body: MEDIA } });
        harness.respond(response());
        check("flush dijadwalkan, tidak langsung", harness.session.size, 0);
        const timerSebelum = harness.timers.length;
        checkTrue("flush memang dijadwalkan", timerSebelum > 0);
        harness.respond(response({ url: "https://cdn.test/video/seg-1.ts", responseHeaders: [{ name: "Content-Type", value: "video/mp2t" }] }));
        check("segmen tidak menjadwalkan flush kedua", harness.timers.length, timerSebelum);

        harness.runTimers();
        check("state tersimpan di storage.session", harness.session.size, 1);
        const stored = harness.session.get(constants.SESSION_KEY);
        checkTrue("isinya array per tab", Array.isArray(stored) && stored.length === 1);
        check("URL stream ikut tersimpan", stored[0].streams[0].url, "https://cdn.test/video/index.m3u8");
        check("hitung segmen ikut tersimpan", stored[0].segments, 1);
        check("storage.local TIDAK pernah disentuh", harness.localCalls.length, 0);
        checkTrue("cookie tidak ikut tersimpan", JSON.stringify(stored).indexOf("cookie") < 0);
    }
    {
        // Yang membangunkan service worker adalah event-nya sendiri, jadi
        // request pertama selalu tiba SEBELUM state lama terbaca.
        const lama = (url) => ({ url: url, kind: "hls", hits: 1, lastSeen: 1, firstSeen: 1 });
        const bangun = () =>
            loaded({
                holdSession: true,
                fetch: { body: MEDIA },
                session: [{ tabId: 7, segments: 4, updatedAt: 1, streams: [lama("https://cdn.test/lama.m3u8")] }]
            });
        const urls = (answer) => answer.streams.map((item) => item.url).sort().join(" ");
        const query = { type: constants.QUERY_MESSAGE, tabId: 7 };

        const harness = await bangun();
        harness.respond(response({ url: "https://cdn.test/baru.m3u8" }));
        const jawaban = harness.message(query);
        await settle();
        harness.releaseSession();
        check(
            "stream yang membangunkan worker dan stream lama sama-sama terlihat",
            urls(await jawaban),
            "https://cdn.test/baru.m3u8 https://cdn.test/lama.m3u8"
        );

        const pindah = await bangun();
        pindah.respond(response({ url: "https://situs.test/lain", type: "main_frame" }));
        pindah.releaseSession();
        check("navigasi saat worker bangun tetap mengosongkan daftar", urls(await pindah.message(query)), "");

        const tutup = await bangun();
        tutup.listeners.removed(7);
        tutup.releaseSession();
        check("tab yang ditutup saat worker bangun tidak hidup lagi", urls(await tutup.message(query)), "");
    }
    {
        // Service worker MV3 bisa dimatikan browser kapan pun; state harus
        // bisa dibaca ulang dari storage.session saat panel dibuka.
        const harness = await loaded({
            session: [
                {
                    tabId: 7,
                    segments: 12,
                    updatedAt: 1700000000000,
                    streams: [{ url: "https://cdn.test/video/index.m3u8", kind: "hls", hits: 3, lastSeen: 1700000000000, firstSeen: 1700000000000 }]
                }
            ]
        });
        const tabs = harness.sniffer._internals.tabs;
        check("state lama dipulihkan", tabs.get(7).streams.size, 1);
        check("hitung segmen dipulihkan", tabs.get(7).segments, 12);
        // install() memulihkan state lalu memasang badge tab aktif, jadi
        // sesudah service worker hidup kembali angkanya langsung benar.
        check("badge ikut dipulihkan", harness.initialBadge.map((arg) => arg.text).join(","), "1");
        check("badge dipasang pada tabnya", harness.initialBadge.map((arg) => arg.tabId).join(","), "7");

        // Entri rusak tidak boleh membuat pemulihan gagal seluruhnya.
        const rusak = await loaded({ session: [null, { tabId: "bukan-angka" }, { tabId: 5 }] });
        check("entri rusak dilewati", rusak.sniffer._internals.tabs.size, 1);
        check("entri sah tetap masuk", rusak.sniffer._internals.tabs.get(5).streams.size, 0);
    }

    // ═══════════════════════════════════════════
    console.log("\n— pesan dari panel —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded({ fetch: { body: MEDIA } });
        harness.respond(response());
        harness.respond(response({ url: "https://cdn.test/video/seg-1.ts", responseHeaders: [{ name: "Content-Type", value: "video/mp2t" }] }));
        await settle();

        const answer = await harness.message({ type: constants.QUERY_MESSAGE, tabId: 7 });
        check("balasannya datar: daftar stream", Array.isArray(answer.streams), true);
        check("satu stream", answer.streams.length, 1);
        check("hitung segmen", answer.segments, 1);
        check("ketersediaan storage.session dilaporkan", answer.sessionStorage, true);
        check("deteksi dilaporkan aktif", answer.detecting, true);
        check("ringkasan manifest ikut terkirim", answer.streams[0].manifest.segmentCount, 3);
        check("pengaturan tidak dibocorkan lewat pesan", answer.settings, undefined);

        const kosong = await harness.message({ type: constants.QUERY_MESSAGE, tabId: 99 });
        check("tab tak dikenal → kosong", kosong.streams.length, 0);
        const tanpaTab = await harness.message({ type: constants.QUERY_MESSAGE });
        check("tanpa tabId → kosong", tanpaTab.streams.length, 0);

        // Pesan yang bukan urusan sniffer harus dilepas, bukan ditelan:
        // background.js punya listener sendiri untuk "dlm-video".
        let ditelan = null;
        harness.listeners.message[0]({ type: "dlm-video", url: "https://a.test/x" }, {}, (value) => {
            ditelan = value;
        });
        check("pesan lain tidak dijawab sniffer", ditelan, null);
        check("pesan null tidak melempar", harness.listeners.message[0](null, {}, () => {}), false);

        // Panel memberi tahu saat sebuah situs baru dikecualikan: state tab
        // itu dibuang sekarang, jangan menunggu navigasi berikutnya.
        const reload = await harness.message({
            type: constants.RELOAD_MESSAGE,
            tabId: 7,
            settings: { enabled: true, disabledSites: ["situs.test"] }
        });
        check("reload dijawab", reload.ok, true);
        check("state tab yang dikecualikan dibuang", harness.sniffer._internals.tabs.has(7), false);
        check("badge-nya dikosongkan", harness.badge[harness.badge.length - 1].text, "");

        // Pengecualian yang tidak menyentuh tab ini tidak menghapus apa pun.
        harness.respond(response({ tabId: 8, initiator: "https://lain.test" }));
        checkTrue("tab lain tercatat lebih dulu", harness.sniffer._internals.tabs.has(8));
        await harness.message({
            type: constants.RELOAD_MESSAGE,
            tabId: 8,
            settings: { enabled: true, disabledSites: ["contoh.test"] }
        });
        check("tab yang tidak dikecualikan tidak ikut terhapus", harness.sniffer._internals.tabs.has(8), true);
    }

    {
        // webRequest bisa hilang kalau permission-nya dibuang dari manifest.
        // Deteksi memang mati, tapi listener pesan dan preferensi harus tetap
        // terpasang: kegagalan yang bisa dijelaskan lebih berguna daripada
        // kegagalan yang sunyi.
        const harness = await loaded({ noWebRequest: true });
        check("listener webRequest tidak dipasang", harness.listeners.response, null);
        checkTrue("listener pesan tetap dipasang", harness.listeners.message.length === 1);
        checkTrue("listener storage tetap dipasang", typeof harness.listeners.changed === "function");
        const answer = await harness.message({ type: constants.QUERY_MESSAGE, tabId: 7 });
        check("panel diberi tahu deteksi mati", answer.detecting, false);
        check("daftar tetap kosong dengan anggun", answer.streams.length, 0);
        check("tidak ada badge dipasang", harness.badge.length, 0);
    }

    // ═══════════════════════════════════════════
    console.log("\n— tab ditutup, storage berubah —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded();
        harness.respond(response());
        checkTrue("state ada", harness.sniffer._internals.tabs.has(7));
        harness.listeners.removed(7);
        check("state dibuang saat tab ditutup", harness.sniffer._internals.tabs.has(7), false);

        harness.listeners.changed({ dlmVideoSettings: { newValue: { enabled: true, disabledSites: ["baru.test"] } } }, "sync");
        check("perubahan storage.sync dibaca", harness.sniffer._internals.settings.disabledSites.join(","), "baru.test");
        harness.listeners.changed({ dlmVideoSettings: { newValue: { enabled: true, disabledSites: ["x.test"] } } }, "local");
        check("area lain diabaikan", harness.sniffer._internals.settings.disabledSites.join(","), "baru.test");

        harness.listeners.activated({ tabId: 42 });
        check("pindah tab memperbarui badge tab itu", harness.badge[harness.badge.length - 1].tabId, 42);
    }

    // ═══════════════════════════════════════════
    console.log("\n— snapshot untuk panel —");
    // ═══════════════════════════════════════════
    {
        const harness = await loaded();
        const tabs = harness.sniffer._internals.tabs;
        tabs.set(3, {
            streams: new Map([
                ["https://a.test/1.m3u8", { url: "https://a.test/1.m3u8", kind: "hls", lastSeen: 100 }],
                ["https://a.test/2.m3u8", { url: "https://a.test/2.m3u8", kind: "hls", lastSeen: 300 }],
                ["https://a.test/3.m3u8", { url: "https://a.test/3.m3u8", kind: "hls", lastSeen: 200 }]
            ]),
            segments: 4,
            updatedAt: 300
        });
        const snapshot = harness.sniffer._internals.snapshotFor(3);
        check("diurut dari yang terakhir terlihat", snapshot.streams.map((item) => item.url).join(","), "https://a.test/2.m3u8,https://a.test/3.m3u8,https://a.test/1.m3u8");
        check("hitung segmen ikut", snapshot.segments, 4);
        check("snapshot tab tak dikenal", harness.sniffer._internals.snapshotFor(77).streams.length, 0);
        check("snapshot tanpa tabId", harness.sniffer._internals.snapshotFor(null).segments, 0);
    }

    // ═══════════════════════════════════════════
    console.log("\n— sumber tidak dipercaya —");
    // ═══════════════════════════════════════════
    {
        // Isi manifest datang dari server, jadi parser tidak boleh melempar
        // apa pun bentuk masukannya: satu playlist rusak tidak boleh
        // mematikan deteksi untuk seluruh sesi browser.
        const masukan = [
            "#EXTM3U\n#EXTINF:\n",
            "#EXTM3U\n#EXT-X-STREAM-INF:\n\n",
            "#EXTM3U\n#EXT-X-TARGETDURATION:abc\n#EXTINF:NaN,\na.ts\n",
            "#EXTM3U\r\n#EXTINF:1,\r\na.ts\r\n#EXT-X-ENDLIST\r\n",
            "#EXTM3U\n" + "#EXTINF:1,\na.ts\n".repeat(5000),
            "#EXTM3U\n#EXT-X-KEY:METHOD=\n",
            "\u0000\u0001\u0002",
            "#EXTM3U\n#" + "A".repeat(100000) + "\n"
        ];
        let melempar = 0;
        for (const teks of masukan) {
            try {
                parsePlaylist(teks, "https://cdn.test/i.m3u8");
                summarizeMpd(teks);
            } catch (error) {
                melempar += 1;
            }
        }
        check("parser tidak melempar untuk masukan rusak", melempar, 0);

        const crlf = parsePlaylist("#EXTM3U\r\n#EXTINF:2,\r\na.ts\r\n#EXT-X-ENDLIST\r\n", "https://cdn.test/");
        check("CRLF ditangani", crlf.segmentCount, 1);
        check("tag tidak menyisakan \\r", crlf.ended, true);
        const banyak = parsePlaylist("#EXTM3U\n" + "#EXTINF:1,\na.ts\n".repeat(5000), "https://cdn.test/");
        check("playlist panjang dihitung penuh", banyak.segmentCount, 5000);

        // URL segmen di dalam playlist dikendalikan server; tidak ada yang
        // boleh ditulis ke log maupun ke disk dari sini.
        checkTrue("URL variant tetap string", typeof parsePlaylist(MASTER, "https://cdn.test/").variants[0].url === "string");
    }

    // ═══════════════════════════════════════════
    console.log("\n— panel: kalimat yang dilihat user —");
    // ═══════════════════════════════════════════
    {
        const panel = loadPopup();
        const base = "https://cdn.test/hls/master.m3u8";

        // Bentuk masukan panel adalah keluaran sniffer apa adanya.
        const masterSummary = rowsToString(panel.manifestSummary({ kind: "hls", manifest: parsePlaylist(MASTER, base) }));
        checkTrue("master: kualitas disebut", /kualitas=640x360 1\.3 Mbps, 1920x1080 5\.0 Mbps/.test(masterSummary));
        check("master: labelnya jumlah kualitas", panel.streamLabel({ kind: "hls", manifest: parsePlaylist(MASTER, base) }), "2 kualitas tersedia");
        check("master: tidak diperingatkan sebagai live", panel.manifestWarning({ kind: "hls", manifest: parsePlaylist(MASTER, base) }), "");

        const vod = parsePlaylist(MEDIA, "https://cdn.test/hls/vod/index.m3u8");
        const vodSummary = rowsToString(panel.manifestSummary({ kind: "hls", manifest: vod }));
        checkTrue("VOD: jumlah segmen disebut", /segmen=3/.test(vodSummary));
        checkTrue("VOD: durasi disebut", /durasi=13 detik/.test(vodSummary));
        checkTrue("VOD: fMP4 disebut", /format=fMP4/.test(vodSummary));
        checkTrue("VOD: discontinuity disebut", /discontinuity=1/.test(vodSummary));
        check("VOD: labelnya VOD", panel.streamLabel({ kind: "hls", manifest: vod }), "VOD");
        check("VOD: tidak ada peringatan", panel.manifestWarning({ kind: "hls", manifest: vod }), "");

        const live = parsePlaylist("#EXTM3U\n#EXTINF:2,\na.ts\n", "https://cdn.test/live/i.m3u8");
        check("live: labelnya live", panel.streamLabel({ kind: "hls", manifest: live }), "live");
        checkTrue("live: user diberi tahu tidak ada titik selesai", /live/.test(panel.manifestWarning({ kind: "hls", manifest: live })));

        const drm = parsePlaylist(ENCRYPTED, "https://cdn.test/e/i.m3u8");
        checkTrue("enkripsi: metode kunci disebut", /enkripsi=SAMPLE-AES/.test(rowsToString(panel.manifestSummary({ kind: "hls", manifest: drm }))));
        checkTrue("enkripsi: diperingatkan", /SAMPLE-AES/.test(panel.manifestWarning({ kind: "hls", manifest: drm })));
        const aes = parsePlaylist('#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI="k"\n#EXTINF:1,\na.ts\n#EXT-X-ENDLIST\n', base);
        // Sejak 0.18.0 DLM membuka AES-128 sendiri (dekripsi CBC ditulis di
        // src/aes.rs), jadi panel tidak lagi menyembunyikan tombolnya. Yang
        // dikatakan berubah dari "ditolak" menjadi "kuncinya diunduh dari URI di
        // playlist" — janji yang harus sama dengan yang dilakukan DLM.
        checkTrue("AES-128: kuncinya disebut", /kunci/.test(panel.manifestWarning({ kind: "hls", manifest: aes })));
        checkTrue("AES-128: bukan penolakan", !/disembunyikan/.test(panel.manifestWarning({ kind: "hls", manifest: aes })));
        check("AES-128 bisa dikirim", panel.canSend({ kind: "hls", manifest: aes }), true);
        check("SAMPLE-AES tidak bisa dikirim", panel.canSend({ kind: "hls", manifest: drm }), false);
        // Penolakan menyebut batasnya, bukan hanya metodenya: user harus tahu
        // mengapa yang ini berbeda dari AES-128 di atas.
        checkTrue("SAMPLE-AES: batasnya disebut", /AES-128/.test(panel.manifestWarning({ kind: "hls", manifest: drm })));

        // Live DAN terenkripsi: keduanya harus dikatakan. "Live" menentukan apa
        // yang didapat user (snapshot), jadi ia tidak boleh tertutup catatan
        // enkripsi.
        const liveAes = parsePlaylist('#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI="k"\n#EXTINF:2,\na.ts\n', base);
        checkTrue("live AES-128: snapshot disebut", /snapshot/.test(panel.manifestWarning({ kind: "hls", manifest: liveAes })));
        checkTrue("live AES-128: kuncinya disebut", /kunci/.test(panel.manifestWarning({ kind: "hls", manifest: liveAes })));

        const mpd = summarizeMpd(MPD);
        const dashSummary = rowsToString(panel.manifestSummary({ kind: "dash", manifest: mpd }));
        checkTrue("DASH: representation disebut", /representation=2/.test(dashSummary));
        checkTrue("DASH: durasi disebut", /durasi=1j 02m/.test(dashSummary));
        checkTrue("DASH: SegmentTemplate disebut", /segment=SegmentTemplate/.test(dashSummary));
        checkTrue("DASH: ContentProtection disebut", /ContentProtection=1/.test(dashSummary));
        checkTrue("DASH ber-DRM diperingatkan", /DRM/.test(panel.manifestWarning({ kind: "dash", manifest: mpd })));
        check("DASH live: labelnya live", panel.streamLabel({ kind: "dash", manifest: mpd }), "live");
        check("DASH VOD: labelnya VOD", panel.streamLabel({ kind: "dash", manifest: summarizeMpd('<MPD type="static"></MPD>') }), "VOD");

        // Keadaan yang paling sering muncul di lapangan dan paling mudah
        // salah ditampilkan: manifest yang belum atau gagal dibaca.
        // Berkas media biasa yang terlihat di jaringan (bukan manifest) justru
        // SUDAH bisa diunduh DLM sekarang: panel memberi tombol kirim untuk
        // itu, dan labelnya bukan "manifest belum dibaca".
        check("berkas biasa bisa dikirim", panel.canSend({ kind: "file" }), true);
        check("audio bisa dikirim", panel.canSend({ kind: "audio" }), true);
        // Fase 3: manifest HLS bisa diunduh DLM sendiri (segmen demi segmen,
        // tanpa ffmpeg), jadi tombol kirimnya muncul. DASH tetap tidak: video
        // dan audionya di track terpisah dan wajib di-mux.
        check("manifest HLS bisa dikirim", panel.canSend({ kind: "hls" }), true);
        check("manifest DASH tidak bisa dikirim", panel.canSend({ kind: "dash" }), false);
        check("segmen tidak pernah dikirim satu-satu", panel.canSend({ kind: "segment" }), false);
        check("jenis tak dikenal tidak dikirim", panel.canSend({ kind: "aneh" }), false);
        check("tanpa stream tidak dikirim", panel.canSend(null), false);
        check(
            "berkas biasa: labelnya Content-Type + jumlah request",
            panel.streamLabel({ kind: "file", contentType: "video/mp4", hits: 3 }),
            "video/mp4 · 3 request"
        );
        check(
            "berkas biasa sekali request tanpa hitungan",
            panel.streamLabel({ kind: "audio", contentType: "audio/mpeg", hits: 1 }),
            "audio/mpeg"
        );
        check(
            "berkas biasa tanpa Content-Type",
            panel.streamLabel({ kind: "file", hits: 1 }),
            "media"
        );
        // Berkas media yang datang berbondong hampir pasti potongan stream
        // (DASH mengirim tiap segmen sebagai video/mp4, sering tanpa ekstensi),
        // jadi tombol kirimnya disembunyikan alih-alih menawarkan unduhan yang
        // isinya beberapa detik video.
        const banyak = [];
        for (let index = 0; index < panel.MAX_SENDABLE_FILES + 1; index += 1) {
            banyak.push({ kind: "file", url: "https://cdn.test/p" + index + ".mp4" });
        }
        check("hitungan berkas media", panel.countKind(banyak, "file"), panel.MAX_SENDABLE_FILES + 1);
        check("berlebihan → tombol kirim disembunyikan", panel.canSend(banyak[0], banyak), false);
        const sedikit = banyak.slice(0, panel.MAX_SENDABLE_FILES);
        check("jumlah wajar → tetap boleh dikirim", panel.canSend(sedikit[0], sedikit), true);
        check(
            "manifest HLS sendirian tetap boleh dikirim",
            panel.canSend({ kind: "hls" }, [{ kind: "hls" }]),
            true
        );
        // Batas "terlalu banyak berkas media" adalah perlindungan terhadap
        // potongan stream yang menyamar sebagai berkas utuh. Manifest bukan
        // potongan, jadi jumlah berkas di halaman tidak boleh menahannya.
        const ramai = banyak.concat([{ kind: "hls", url: "https://cdn.test/i.m3u8" }]);
        check("manifest tidak ditahan batas jumlah berkas", panel.canSend(ramai[ramai.length - 1], ramai), true);
        check("berkas di halaman ramai tetap ditahan", panel.canSend(ramai[0], ramai), false);
        // Manifest yang GAGAL dibaca tetap boleh dikirim: ekstensi membacanya
        // tanpa Referer dan cookie halaman, sedangkan DLM mem-probe sendiri
        // dengan keduanya. Menahan tombolnya berarti menyembunyikan stream yang
        // sebenarnya bisa diunduh.
        check("manifest belum dibaca boleh dikirim", panel.isDownloadableHls({ kind: "hls" }), true);
        check(
            "manifest gagal dibaca boleh dikirim",
            panel.isDownloadableHls({ kind: "hls", manifest: { error: "HTTP 403" } }),
            true
        );
        check(
            "METHOD=NONE bukan enkripsi",
            panel.activeKeyMethods({ keyMethods: ["NONE"] }).length,
            0
        );
        check(
            "keyMethods bukan array dianggap kosong",
            panel.activeKeyMethods({ keyMethods: null }).length,
            0
        );
        check("manifest tanpa keyMethods boleh dikirim", panel.isDownloadableHls({}), true);
        // AES-128 bukan alasan menahan tombol; metode lain tetap alasan.
        check(
            "AES-128 bukan metode yang ditolak",
            panel.unsupportedKeyMethods({ keyMethods: ["AES-128"] }).length,
            0
        );
        check(
            "satu metode yang tidak bisa dibuka sudah cukup untuk menahan",
            panel.unsupportedKeyMethods({ keyMethods: ["AES-128", "SAMPLE-AES"] }).join(","),
            "SAMPLE-AES"
        );
        check(
            "playlist AES-128 boleh dikirim",
            panel.isDownloadableHls({ kind: "hls", manifest: { keyMethods: ["NONE", "AES-128"] } }),
            true
        );
        check(
            "playlist SAMPLE-AES tidak boleh dikirim",
            panel.isDownloadableHls({ kind: "hls", manifest: { keyMethods: ["SAMPLE-AES"] } }),
            false
        );

        // Nama usulan: hanya untuk manifest HLS. Nama turunan URL manifest
        // hampir selalu "index.m3u8" atau token CDN, jadi tanpa usulan setiap
        // unduhan HLS akan bernama index.ts, index (1).ts, dan seterusnya.
        check(
            "judul tab jadi usulan nama untuk HLS",
            panel.hintFor({ kind: "hls" }, { title: "  Judul Video  " }),
            "Judul Video"
        );
        check("berkas biasa tanpa usulan nama", panel.hintFor({ kind: "file" }, { title: "Judul" }), null);
        check("audio tanpa usulan nama", panel.hintFor({ kind: "audio" }, { title: "Judul" }), null);
        check("DASH tanpa usulan nama", panel.hintFor({ kind: "dash" }, { title: "Judul" }), null);
        check("tab tanpa judul", panel.hintFor({ kind: "hls" }, { title: "   " }), null);
        check("tab tanpa judul sama sekali", panel.hintFor({ kind: "hls" }, {}), null);
        check("tanpa tab", panel.hintFor({ kind: "hls" }, null), null);
        check("judul bukan string", panel.hintFor({ kind: "hls" }, { title: 42 }), null);
        check("tanpa stream", panel.hintFor(null, { title: "Judul" }), null);

        check("countKind tahan masukan bukan array", panel.countKind(null, "file"), 0);
        check("countKind menghitung audio terpisah", panel.countKind(banyak, "audio"), 0);
        check("belum dibaca", panel.streamLabel({ kind: "hls", manifest: null }), "manifest belum dibaca");
        check("gagal dibaca", panel.streamLabel({ kind: "hls", manifest: { error: "HTTP 403" } }), "gagal dibaca");
        checkTrue("kesalahan server ditampilkan", /HTTP 403/.test(rowsToString(panel.manifestSummary({ kind: "hls", manifest: { error: "HTTP 403" } }))));
        check("kesalahan tidak diperingatkan dua kali", panel.manifestWarning({ kind: "hls", manifest: { error: "HTTP 403" } }), "");

        check("label HLS", panel.kindLabel("hls"), "HLS");
        check("label DASH", panel.kindLabel("dash"), "DASH");
        check("label berkas", panel.kindLabel("file"), "berkas");
        check("label audio", panel.kindLabel("audio"), "audio");
        check("label tak dikenal", panel.kindLabel("aneh"), "aneh");
        check("label kosong", panel.kindLabel(null), "?");
        check("warna badge DASH beda", panel.kindClass("dash"), "dash");
        check("warna badge HLS netral", panel.kindClass("hls"), "");

        check("durasi 0 tidak ditampilkan", panel.formatDuration(0), "");
        check("durasi detik", panel.formatDuration(45), "45 detik");
        check("durasi menit", panel.formatDuration(125), "2m 05d");
        check("durasi jam", panel.formatDuration(3723), "1j 02m");
        check("durasi bukan angka", panel.formatDuration("lama"), "");
        check("bandwidth di bawah 10 Mbps satu desimal", panel.formatBandwidth(1280000), "1.3 Mbps");
        check("bandwidth di atas 10 Mbps bulat", panel.formatBandwidth(12000000), "12 Mbps");
        check("bandwidth 0 tidak ditampilkan", panel.formatBandwidth(0), "");
        checkTrue("variant tanpa label tetap ada teksnya", panel.variantList([{}]).length > 0);
        check("daftar variant kosong", panel.variantList([]), "tidak ada");

        // Pengaturan: panel hanya mengubah disabledSites, jadi field lain
        // yang dipakai content.js harus selamat dari penulisan balik.
        const normalized = panel.normalizeSettings({
            enabled: false,
            minDurationSecs: 25,
            minWidthPx: 320,
            disabledSites: [".Contoh.TEST/halaman", 42, null, ""]
        });
        check("enabled dibaca", normalized.enabled, false);
        check("minDurationSecs dipertahankan", normalized.minDurationSecs, 25);
        check("minWidthPx dipertahankan", normalized.minWidthPx, 320);
        check("situs dinormalkan", normalized.disabledSites.join(","), "contoh.test");
        check("durasi negatif jatuh ke bawaan", panel.normalizeSettings({ minDurationSecs: -5 }).minDurationSecs, 10);
        check("durasi tak masuk akal dijepit", panel.normalizeSettings({ minDurationSecs: 999999 }).minDurationSecs, 3600);
        check("lebar tak masuk akal dijepit", panel.normalizeSettings({ minWidthPx: 99999 }).minWidthPx, 4096);
        check("objek kosong pakai nilai bawaan", panel.normalizeSettings({}).enabled, true);
        check("bukan objek pakai nilai bawaan", panel.normalizeSettings("x").minWidthPx, 200);
        check("nilai bawaan sama dengan content.js", panel.normalizeSettings(null).minDurationSecs, 10);
    }

    // ═══════════════════════════════════════════
    console.log("\n— panel: pemilih kualitas —");
    // ═══════════════════════════════════════════
    {
        const panel = loadPopup();
        const base = "https://cdn.test/hls/master.m3u8";
        const master = { kind: "hls", url: base, manifest: parsePlaylist(MASTER, base) };

        // Tangga kualitas diurutkan tinggi lebih dulu: itulah urutan yang
        // dibaca user sebagai "dari terbaik ke paling hemat", dan nilai tiap
        // pilihan adalah bitrate yang dikirim ke DLM sebagai batas.
        const options = panel.qualityOptions(master);
        check("dua kualitas ditawarkan", options.length, 2);
        check("kualitas tertinggi lebih dulu", options[0].value, 5000000);
        check("labelnya menyebut resolusi dan bitrate", options[0].label, "1920x1080 5.0 Mbps");
        check("kualitas terendah terakhir", options[1].value, 1280000);
        check("label terendah ikut terbaca", options[1].label, "640x360 1.3 Mbps");

        // Semua variant menyebut rata-rata: DLM membandingkan batas dengan
        // rata-rata, jadi panel harus mengirim angka yang sama. Puncak 720p di
        // sini (7 Mbps) melewati rata-rata 1080p (5 Mbps).
        const vbr = {
            kind: "hls",
            manifest: {
                isMaster: true,
                variants: [
                    { bandwidth: 8000000, averageBandwidth: 5000000, resolution: "1920x1080" },
                    { bandwidth: 7000000, averageBandwidth: 3000000, resolution: "1280x720" }
                ]
            }
        };
        const rata = panel.qualityOptions(vbr);
        check("batas memakai rata-rata kalau semua menyebutnya", rata.map((o) => o.value).join(), "5000000,3000000");
        check("label memakai angka yang sama", rata[1].label, "1280x720 3.0 Mbps");

        // Hanya master playlist yang punya pilihan. Media playlist langsung
        // sudah satu kualitas, jadi menawarkan "pilihan" di sana adalah
        // kebohongan yang membuat user menunggu kualitas yang tidak ada.
        const vodUrl = "https://cdn.test/v.m3u8";
        const vod = { kind: "hls", url: vodUrl, manifest: parsePlaylist(MEDIA, vodUrl) };
        check("media playlist tidak menawarkan pilihan", panel.qualityOptions(vod).length, 0);
        const file = { kind: "file", url: "https://cdn.test/a.mp4" };
        check("berkas biasa tidak menawarkan pilihan", panel.qualityOptions(file).length, 0);
        const gagal = { kind: "hls", manifest: { error: "403" } };
        check("manifest gagal dibaca tidak menawarkan pilihan", panel.qualityOptions(gagal).length, 0);
        check("stream tanpa manifest tidak menawarkan pilihan", panel.qualityOptions(null).length, 0);
        const tanpaAngka = { kind: "hls", manifest: { isMaster: true, variants: [{ url: "a.m3u8" }] } };
        check("variant tanpa bitrate tidak ditawarkan", panel.qualityOptions(tanpaAngka).length, 0);

        // Yang dikirim ke DLM adalah BATAS, bukan index: DLM membaca master
        // playlist-nya sendiri, jadi keduanya tidak perlu sepakat soal urutan.
        // "Otomatis" (string kosong) harus jadi null, bukan 0 — 0 adalah batas
        // yang tidak bisa dipenuhi variant mana pun dan hasilnya kualitas
        // terendah, bukan terbaik.
        check("pilihan jadi angka bitrate", panel.ceilingFor(master, "1280000"), 1280000);
        check("otomatis jadi null", panel.ceilingFor(master, ""), null);
        check("pilihan rusak jadi null", panel.ceilingFor(master, "abc"), null);
        check("tanpa pilihan jadi null", panel.ceilingFor(master, undefined), null);
        check("nol jadi null", panel.ceilingFor(master, "0"), null);
        check("berkas biasa tidak pernah dibatasi", panel.ceilingFor(file, "1280000"), null);

        // Payload yang benar-benar dikirim ke background.js.
        panel.sendUrl(base, "https://situs.test/nonton", null, 1280000);
        check("payload membawa batas bitrate", panel.sent[0].max_bandwidth, 1280000);
        check("payload tetap membawa url", panel.sent[0].url, base);
        check("payload tetap membawa referer", panel.sent[0].referer, "https://situs.test/nonton");
        panel.sendUrl(base, "https://situs.test/nonton", null, null);
        checkTrue("tanpa pilihan: key-nya tidak ada sama sekali", !("max_bandwidth" in panel.sent[1]));
    }

    console.log(fails === 0 ? "\nSEMUA LULUS" : `\n${fails} GAGAL`);
    process.exit(fails === 0 ? 0 : 1);
}

main().catch((error) => {
    console.error("Harness gagal:", error);
    process.exit(1);
});
