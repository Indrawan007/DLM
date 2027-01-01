// DLM Download Manager — pengendus stream (HLS / DASH)
//
// Fase 2 dari docs/rencana-fitur-download-video.md.
//
// Yang dilakukan: mengamati lalu lintas jaringan tab, mengenali manifest HLS
// (.m3u8) dan DASH (.mpd), lalu MEMBACA manifest-nya untuk membedakan master
// playlist (daftar kualitas) dari media playlist (daftar segmen) dan untuk
// melaporkan apakah streamnya VOD atau live serta apakah terenkripsi.
//
// Yang SENGAJA tidak dilakukan: mengunduh stream. DLM belum punya downloader
// segmen maupun muxer (Fase 3), jadi panel hanya melaporkan. Mengirim URL
// .m3u8 ke antrian unduh sekarang akan menghasilkan berkas TEKS berisi
// playlist — jauh lebih menyesatkan daripada tidak menawarkan apa pun.
//
// `webRequest` dipakai OBSERVASIONAL saja. `webRequestBlocking` memang tidak
// tersedia untuk ekstensi MV3 biasa, dan tidak ada yang perlu diblokir: kita
// hanya menonton, tidak pernah mengubah atau menahan request halaman.
//
// Berkas ini dimuat di konteks background saja (service worker MV3 lewat
// importScripts, event page MV2 lewat manifest "scripts"). popup.js TIDAK
// memuatnya — popup bertanya lewat pesan, karena menyimpan state di dua
// tempat sekaligus hanya menciptakan dua sumber kebenaran.

const DlmSniffer = (function () {
    "use strict";

    const SESSION_KEY = "dlmStreams";
    const SETTINGS_KEY = "dlmVideoSettings";
    // Kedua jenis pesan ini juga ditulis di popup.js dan harus sama. popup
    // tidak memuat berkas ini supaya tidak ikut mendaftarkan listener.
    const QUERY_MESSAGE = "dlm-streams-query";
    const RELOAD_MESSAGE = "dlm-streams-reload";

    // Batas state. Tanpa ini, tab yang memutar stream live semalaman menumpuk
    // ribuan entri di memori dan di storage.session.
    const MAX_STREAMS_PER_TAB = 20;
    const MAX_TABS = 40;
    const MAX_VARIANTS = 24;
    // Manifest HLS yang wajar berukuran kilobyte. Batas ini dijaga SELAMA
    // body dibaca, bukan sesudahnya — persis alasan `BufReader::take` dipakai
    // di src/server.rs: memeriksa panjang setelah seluruhnya masuk memori
    // berarti satu URL nakal bisa memaksa alokasi tak terbatas.
    // Selaras MAX_MANIFEST_BYTES di src/stream.rs: film panjang dengan URL
    // bertoken bisa menghabiskan beberapa megabyte.
    const MAX_MANIFEST_BYTES = 8 * 1024 * 1024;
    const MANIFEST_TIMEOUT_MS = 8000;
    const FLUSH_DELAY_MS = 1000;

    const OBSERVED_TYPES = ["main_frame", "media", "xmlhttprequest", "other"];

    // tabId -> { streams: Map(url -> item), segments, updatedAt }
    const tabs = new Map();
    let flushTimer = 0;
    let settings = { enabled: true, disabledSites: [] };
    // Janji pemulihan state yang sedang atau sudah berjalan, dan apakah ia
    // sudah selesai. Dua hal terpisah: lihat whenReady().
    let rehydration = null;
    let ready = false;
    // Diisi install(): false berarti webRequest tidak tersedia dan tidak ada
    // satu pun stream yang akan terlihat. Panel menampilkannya sebagai alasan.
    let detecting = false;

    // ═══════════════════════════════════════════
    //  LOGIKA MURNI (diuji tests/extension_logic_test.js)
    // ═══════════════════════════════════════════

    function headerValue(headers, name) {
        if (!Array.isArray(headers)) {
            return "";
        }
        const wanted = String(name).toLowerCase();
        for (const header of headers) {
            if (header && typeof header.name === "string" && header.name.toLowerCase() === wanted) {
                return typeof header.value === "string" ? header.value : "";
            }
        }
        return "";
    }

    function pathname(url) {
        try {
            return new URL(url).pathname;
        } catch (error) {
            return "";
        }
    }

    function hostOf(url) {
        try {
            return new URL(url).hostname.toLowerCase();
        } catch (error) {
            return "";
        }
    }

    // Content-Type yang jelas bukan media. Diperlukan karena `.ts` adalah
    // ekstensi berkas TypeScript juga, dan tanpa penyaring ini satu situs
    // yang memuat `app.ts` akan tercatat sebagai "segmen video".
    const NON_MEDIA_TYPES = ["text/", "javascript", "ecmascript", "json", "html", "xml", "css"];

    function isNonMedia(type) {
        // application/dash+xml memang mengandung "xml", jadi pemeriksaannya
        // harus didahulukan di classify() sebelum penyaring ini dipakai.
        return NON_MEDIA_TYPES.some((needle) => type.includes(needle));
    }

    // Jenis permintaan dari Content-Type dan/atau ekor path.
    //
    // Content-Type didahulukan karena lebih bisa dipercaya: banyak server
    // menyajikan manifest tanpa ekstensi .m3u8 di URL-nya (mis.
    // `/manifest?token=…`), dan sebaliknya ada CDN yang menamai segmen
    // `.mp4` padahal isinya MPEG-TS.
    function classify(contentType, url) {
        const type = typeof contentType === "string" ? contentType.toLowerCase() : "";
        const path = pathname(url).toLowerCase();
        const ends = (ext) => path.endsWith(ext);

        if (type.includes("mpegurl") || ends(".m3u8") || ends(".m3u")) {
            return "hls";
        }
        // application/dash+xml mengandung "xml", jadi pemeriksaan ini harus
        // lebih dulu daripada penyaring non-media di bawah.
        if (type.includes("dash+xml") || ends(".mpd")) {
            return "dash";
        }
        // Segmen diperiksa SEBELUM "video/" apa pun: segmen HLS dikirim
        // sebagai video/mp2t dan segmen fMP4 sebagai video/mp4, jadi aturan
        // `type.startsWith("video/") -> file` yang diletakkan lebih dulu akan
        // menamai tiap segmen sebagai berkas tersendiri — satu film muncul
        // sebagai 20 "video" di panel dan hitung segmennya tetap nol.
        if (type.includes("mp2t") || type.includes("iso.segment")) {
            return "segment";
        }
        // Segmen fMP4 sering dikirim sebagai video/mp4 biasa, jadi ekstensinya
        // harus diperiksa sebelum aturan "video/" di bawah — tapi tetap
        // sesudah penyaring non-media, supaya halaman 404 (text/html) yang
        // kebetulan bernama .m4s tidak ikut terhitung sebagai segmen.
        if ((ends(".m4s") || ends(".m4f")) && !isNonMedia(type)) {
            return "segment";
        }
        if (type.startsWith("video/")) {
            return "file";
        }
        if (type.startsWith("audio/")) {
            return "audio";
        }
        // Dari sini ke bawah hanya menebak dari ekstensi URL, jadi penyaring
        // non-media diterapkan: `.ts` adalah ekstensi TypeScript juga, dan
        // `.mp4` bisa saja nama berkas pada respons HTML.
        if (isNonMedia(type)) {
            return null;
        }
        if (ends(".ts")) {
            return "segment";
        }
        if (ends(".mp4") || ends(".webm") || ends(".m4v") || ends(".ogv") || ends(".mov")) {
            return "file";
        }
        return null;
    }

    // Parser atribut gaya playlist HLS: `NAME=value,NAME2="a,b"`.
    //
    // Nilai boleh dikutip dan boleh mengandung koma (CODECS hampir selalu
    // begitu: `"avc1.640028,mp4a.40.2"`), jadi memisahkan dengan split(",")
    // akan memotong di tempat yang salah.
    function parseAttributes(text) {
        const out = {};
        const source = String(text);
        let index = 0;
        while (index < source.length) {
            const eq = source.indexOf("=", index);
            if (eq < 0) {
                break;
            }
            const name = source.slice(index, eq).trim().toUpperCase();
            let cursor = eq + 1;
            let value;
            if (source[cursor] === '"') {
                const end = source.indexOf('"', cursor + 1);
                if (end < 0) {
                    break;
                }
                value = source.slice(cursor + 1, end);
                cursor = end + 1;
            } else {
                let end = cursor;
                while (end < source.length && source[end] !== ",") {
                    end += 1;
                }
                value = source.slice(cursor, end);
                cursor = end;
            }
            if (name) {
                out[name] = value.trim();
            }
            while (cursor < source.length && (source[cursor] === "," || source[cursor] === " ")) {
                cursor += 1;
            }
            index = cursor;
        }
        return out;
    }

    // URL di dalam manifest bisa relatif terhadap lokasi manifest itu sendiri,
    // jadi harus diselesaikan terhadap URL FINAL (sesudah redirect), bukan
    // terhadap URL yang diminta pertama kali.
    function resolveUrl(baseUrl, reference) {
        try {
            return new URL(reference, baseUrl).href;
        } catch (error) {
            return reference;
        }
    }

    // Baca playlist HLS. Satu fungsi untuk master maupun media playlist:
    // pembedanya adalah ada tidaknya `#EXT-X-STREAM-INF`.
    function parsePlaylist(text, baseUrl) {
        const lines = String(text).split(/\r?\n/);
        const result = {
            valid: false,
            isMaster: false,
            variants: [],
            segmentCount: 0,
            totalDuration: 0,
            targetDuration: null,
            ended: false,
            playlistType: null,
            keyMethods: [],
            hasByteRange: false,
            hasInitSegment: false,
            discontinuities: 0,
            error: null
        };
        let pendingVariant = null;
        let pendingDuration = null;

        for (const rawLine of lines) {
            const line = rawLine.trim();
            if (!line) {
                continue;
            }
            if (line === "#EXTM3U") {
                result.valid = true;
                continue;
            }
            if (!line.startsWith("#")) {
                // Baris URI: milik variant yang menunggu, atau sebuah segmen.
                if (pendingVariant) {
                    if (result.variants.length < MAX_VARIANTS) {
                        result.variants.push({
                            bandwidth: Number(pendingVariant.BANDWIDTH) || 0,
                            averageBandwidth: Number(pendingVariant["AVERAGE-BANDWIDTH"]) || 0,
                            resolution: pendingVariant.RESOLUTION || "",
                            codecs: pendingVariant.CODECS || "",
                            url: resolveUrl(baseUrl, line)
                        });
                    }
                    pendingVariant = null;
                } else if (pendingDuration !== null) {
                    result.segmentCount += 1;
                    result.totalDuration += pendingDuration;
                    pendingDuration = null;
                }
                continue;
            }

            // Tag diambil SEBELUM titik dua, bukan lewat startsWith: kalau
            // tidak, "EXT-X-DISCONTINUITY" ikut menangkap
            // "EXT-X-DISCONTINUITY-SEQUENCE" dan hitungannya melenceng.
            const tag = line.slice(1).split(":")[0];
            const value = line.slice(tag.length + 2);
            switch (tag) {
                case "EXT-X-STREAM-INF":
                    result.isMaster = true;
                    pendingVariant = parseAttributes(value);
                    break;
                case "EXTINF": {
                    const seconds = parseFloat(value.split(",")[0]);
                    pendingDuration = Number.isFinite(seconds) && seconds > 0 ? seconds : 0;
                    break;
                }
                case "EXT-X-ENDLIST":
                    result.ended = true;
                    break;
                case "EXT-X-TARGETDURATION": {
                    const seconds = parseFloat(value);
                    result.targetDuration = Number.isFinite(seconds) ? seconds : null;
                    break;
                }
                case "EXT-X-PLAYLIST-TYPE":
                    result.playlistType = value.trim() || null;
                    break;
                case "EXT-X-KEY": {
                    const method = (parseAttributes(value).METHOD || "").toUpperCase();
                    if (method && method !== "NONE" && result.keyMethods.indexOf(method) < 0) {
                        result.keyMethods.push(method);
                    }
                    break;
                }
                case "EXT-X-MAP":
                    // fMP4: ada init segment yang wajib ikut, kalau tidak
                    // hasilnya tidak bisa diputar sama sekali.
                    result.hasInitSegment = true;
                    break;
                case "EXT-X-BYTERANGE":
                    result.hasByteRange = true;
                    break;
                case "EXT-X-DISCONTINUITY":
                    result.discontinuities += 1;
                    break;
                default:
                    break;
            }
        }

        // EXTINF dinyatakan sampai tiga desimal, jadi penjumlahan dibulatkan
        // ke milidetik: tanpa itu 5.005 + 4.5 + 3.0 tersimpan sebagai
        // 12.504999999999999 dan angka itulah yang tampil di panel.
        result.totalDuration = Math.round(result.totalDuration * 1000) / 1000;

        if (!result.valid) {
            result.error = "bukan playlist HLS (tidak ada #EXTM3U)";
        }
        return result;
    }

    // Ringkasan MPD (DASH) tanpa parser XML.
    //
    // Sengaja dangkal: mengunduh DASH butuh menggabungkan video dan audio dari
    // dua representation terpisah, yang praktis selalu memerlukan ffmpeg. Fase
    // 2 hanya perlu tahu "ini DASH, durasinya sekian, ada ContentProtection
    // atau tidak" — dan itu terbaca dari atributnya tanpa DOMParser.
    function summarizeMpd(text) {
        const body = String(text);
        const attr = (name) => {
            const found = body.match(new RegExp("(?:^|\\s)" + name + '="([^"]*)"'));
            return found ? found[1] : "";
        };
        const count = (pattern) => (body.match(pattern) || []).length;
        return {
            valid: body.indexOf("<MPD") >= 0,
            type: attr("type") || "static",
            durationSecs: parseIsoDuration(attr("mediaPresentationDuration")),
            minBufferTime: attr("minBufferTime"),
            representations: count(/<Representation[\s>]/g),
            segmentTemplate: body.indexOf("<SegmentTemplate") >= 0,
            segmentList: body.indexOf("<SegmentList") >= 0,
            numberedTemplate: /\$Number\$|\$Number%/.test(body),
            timedTemplate: body.indexOf("$Time$") >= 0,
            contentProtections: count(/<ContentProtection[\s>]/g),
            error: body.indexOf("<MPD") >= 0 ? null : "bukan MPD"
        };
    }

    // "PT1H2M3.5S" -> detik. 0 kalau tidak terbaca.
    function parseIsoDuration(value) {
        if (typeof value !== "string" || !value) {
            return 0;
        }
        const found = value.match(/^P(?:(\d+)D)?T?(?:(\d+)H)?(?:(\d+)M)?(?:([\d.]+)S)?$/i);
        if (!found) {
            return 0;
        }
        const days = Number(found[1]) || 0;
        const hours = Number(found[2]) || 0;
        const minutes = Number(found[3]) || 0;
        const seconds = Number(found[4]) || 0;
        return days * 86400 + hours * 3600 + minutes * 60 + seconds;
    }

    // ═══════════════════════════════════════════
    //  STATE PER TAB
    // ═══════════════════════════════════════════

    function siteBlocked(initiator) {
        const host = hostOf(initiator || "");
        if (!host) {
            // Asal request tidak diketahui: jangan menebak. Deteksi bersifat
            // pasif (hanya mencatat), jadi gagal terbuka di sini lebih kecil
            // risikonya daripada melewatkan stream yang sah.
            return false;
        }
        return settings.disabledSites.some(
            (site) => site !== "" && (host === site || host.endsWith("." + site))
        );
    }

    function entryFor(tabId) {
        let entry = tabs.get(tabId);
        if (!entry) {
            if (tabs.size >= MAX_TABS) {
                pruneOldestTab();
            }
            entry = { streams: new Map(), segments: 0, updatedAt: Date.now() };
            tabs.set(tabId, entry);
        }
        return entry;
    }

    function pruneOldestTab() {
        let oldestId = null;
        let oldestAt = Infinity;
        tabs.forEach((entry, tabId) => {
            if (entry.updatedAt < oldestAt) {
                oldestAt = entry.updatedAt;
                oldestId = tabId;
            }
        });
        if (oldestId !== null) {
            tabs.delete(oldestId);
        }
    }

    // Catat satu respons. Mengembalikan true kalau jumlah stream berubah,
    // yaitu satu-satunya keadaan yang membuat badge perlu diperbarui —
    // memanggil setBadgeText pada tiap segmen (bisa ribuan per film) hanya
    // membebani browser tanpa mengubah apa pun yang terlihat.
    function recordStream(details, kind) {
        const entry = entryFor(details.tabId);
        entry.updatedAt = Date.now();

        if (kind === "segment") {
            // Segmen hanya DIHITUNG, tidak disimpan URL-nya: satu film bisa
            // berisi ribuan segmen dan daftarnya tidak berguna bagi user.
            entry.segments += 1;
            scheduleFlush();
            return false;
        }

        const existing = entry.streams.get(details.url);
        if (existing) {
            existing.hits += 1;
            existing.lastSeen = entry.updatedAt;
            existing.kind = kind;
            scheduleFlush();
            return false;
        }

        if (entry.streams.size >= MAX_STREAMS_PER_TAB) {
            // Buang yang paling lama tidak terlihat: manifest yang masih
            // dipakai akan muncul lagi di respons berikutnya.
            let staleUrl = null;
            let staleAt = Infinity;
            entry.streams.forEach((item, url) => {
                if (item.lastSeen < staleAt) {
                    staleAt = item.lastSeen;
                    staleUrl = url;
                }
            });
            if (staleUrl !== null) {
                entry.streams.delete(staleUrl);
            }
        }

        const item = {
            url: details.url,
            kind: kind,
            contentType: headerValue(details.responseHeaders, "content-type").slice(0, 120),
            frameId: typeof details.frameId === "number" ? details.frameId : -1,
            initiator: details.initiator || details.originUrl || details.documentUrl || "",
            firstSeen: entry.updatedAt,
            lastSeen: entry.updatedAt,
            hits: 1,
            manifest: null
        };
        entry.streams.set(details.url, item);
        scheduleFlush();

        if (kind === "hls" || kind === "dash") {
            inspectManifest(item);
        }
        return true;
    }

    // Baca manifest untuk membedakan master dari media playlist, dan untuk
    // melaporkan VOD/live serta enkripsi.
    //
    // `webRequest` tidak bisa melihat body respons, jadi satu-satunya jalan
    // adalah meminta sendiri. Request ini memakai cookie origin tersebut
    // (`credentials: "include"`): banyak situs menolak melayani manifest tanpa
    // sesi login, dan tanpa itu hasilnya terlihat seperti "stream rusak".
    async function inspectManifest(item) {
        const controller = new AbortController();
        const timer = setTimeout(() => controller.abort(), MANIFEST_TIMEOUT_MS);
        try {
            const response = await fetch(item.url, {
                credentials: "include",
                redirect: "follow",
                signal: controller.signal
            });
            if (!response.ok) {
                item.manifest = { error: "HTTP " + response.status };
                scheduleFlush();
                return;
            }
            const declared = Number(responseHeader(response, "content-length"));
            if (declared > MAX_MANIFEST_BYTES) {
                item.manifest = { error: "manifest terlalu besar (" + declared + " byte)" };
                scheduleFlush();
                return;
            }
            const body = await readBodyLimited(response, MAX_MANIFEST_BYTES);
            // URL FINAL sesudah redirect: URI relatif di dalam manifest harus
            // diselesaikan terhadap URL ini, bukan terhadap URL asal.
            const base = response.url || item.url;
            item.manifest = item.kind === "dash" ? summarizeMpd(body) : parsePlaylist(body, base);
            scheduleFlush();
        } catch (error) {
            item.manifest = { error: describeError(error) };
            scheduleFlush();
        } finally {
            clearTimeout(timer);
        }
    }

    function responseHeader(response, name) {
        try {
            return response.headers.get(name) || "";
        } catch (error) {
            return "";
        }
    }

    function describeError(error) {
        if (error && error.name === "AbortError") {
            return "waktu membaca manifest habis";
        }
        const message = error && error.message ? error.message : String(error);
        return message.slice(0, 160);
    }

    // Baca body sampai batas byte, bukan sesudahnya selesai.
    async function readBodyLimited(response, limit) {
        if (!response.body || typeof response.body.getReader !== "function") {
            // Fallback tanpa reader tidak bisa menegakkan batas SELAMA
            // membaca, tetapi deklarasi Content-Length tetap bisa menolak
            // yang jelas-jelas terlalu besar sebelum body ditelan utuh.
            const declared = Number(responseHeader(response, "content-length"));
            if (declared > limit) {
                throw tooLarge(limit);
            }
            const text = await response.text();
            if (text.length > limit) {
                throw tooLarge(limit);
            }
            return text;
        }
        const reader = response.body.getReader();
        const decoder = new TextDecoder("utf-8");
        let out = "";
        let total = 0;
        for (;;) {
            const step = await reader.read();
            if (step.done) {
                break;
            }
            total += step.value.byteLength;
            out += decoder.decode(step.value, { stream: true });
            if (total > limit) {
                // Yang sudah terbaca tidak dipakai: playlist yang terpotong
                // tampak sah, tapi durasi dan jumlah segmennya salah.
                try {
                    await reader.cancel();
                } catch (error) {
                    // Tidak ada yang bisa dilakukan, dan tidak perlu.
                }
                throw tooLarge(limit);
            }
        }
        return out;
    }

    function tooLarge(limit) {
        return new Error("manifest terlalu besar (lebih dari " + limit + " byte)");
    }

    // ═══════════════════════════════════════════
    //  PERSISTENSI (storage.session)
    // ═══════════════════════════════════════════
    //
    // Service worker MV3 bisa dimatikan browser kapan pun dan seluruh state di
    // modul ini ikut hilang. storage.session bertahan selama sesi browser TAPI
    // tidak pernah menyentuh disk — berbeda dari storage.local, yang akan
    // menuliskan URL tontonan user ke profilnya. Repo ini menolak menyimpan
    // cookie ke disk, jadi menyimpan jejak tontonan ke disk jelas juga tidak
    // boleh.
    //
    // Kalau storage.session tidak ada (Firefox lama), state hanya hidup di
    // memori dan hilang saat event page dimuat ulang. Itu diterima dan dicatat
    // di README, daripada jatuh ke storage.local.

    function hasSessionStorage() {
        return Boolean(chrome.storage && chrome.storage.session && chrome.storage.session.set);
    }

    function scheduleFlush() {
        if (flushTimer || !hasSessionStorage()) {
            return;
        }
        // setTimeout di service worker tidak dijamin bertahan kalau worker-nya
        // mati lebih dulu. flush() juga dipanggil pada event tab, jadi satu
        // putaran yang hilang tidak membuat state basi selamanya.
        flushTimer = setTimeout(() => {
            flushTimer = 0;
            flush();
        }, FLUSH_DELAY_MS);
    }

    function serialize() {
        const out = [];
        tabs.forEach((entry, tabId) => {
            out.push({
                tabId: tabId,
                segments: entry.segments,
                updatedAt: entry.updatedAt,
                streams: Array.from(entry.streams.values())
            });
        });
        return out;
    }

    function flush() {
        if (!hasSessionStorage()) {
            return;
        }
        const payload = {};
        payload[SESSION_KEY] = serialize();
        try {
            chrome.storage.session.set(payload, () => {
                if (chrome.runtime.lastError) {
                    console.warn("DLM: state stream gagal disimpan:", chrome.runtime.lastError.message);
                }
            });
        } catch (error) {
            console.warn("DLM:", error);
        }
    }

    function rehydrate() {
        if (rehydration) {
            return rehydration;
        }
        if (!hasSessionStorage()) {
            ready = true;
            rehydration = Promise.resolve();
            return rehydration;
        }
        rehydration = new Promise((done) => {
            const resolve = () => {
                ready = true;
                done();
            };
            try {
                chrome.storage.session.get(SESSION_KEY, (stored) => {
                    if (chrome.runtime.lastError || !stored || !Array.isArray(stored[SESSION_KEY])) {
                        resolve();
                        return;
                    }
                    for (const entry of stored[SESSION_KEY]) {
                        if (!entry || typeof entry.tabId !== "number") {
                            continue;
                        }
                        const streams = new Map();
                        const items = Array.isArray(entry.streams) ? entry.streams : [];
                        for (const item of items) {
                            if (item && typeof item.url === "string") {
                                streams.set(item.url, item);
                            }
                        }
                        tabs.set(entry.tabId, {
                            streams: streams,
                            segments: Number(entry.segments) || 0,
                            updatedAt: Number(entry.updatedAt) || Date.now()
                        });
                    }
                    resolve();
                });
            } catch (error) {
                resolve();
            }
        });
        return rehydration;
    }

    // Jalankan `action` sesudah state lama terbaca.
    //
    // Service worker yang mati dihidupkan lagi OLEH event-nya, jadi request
    // pertama selalu tiba sebelum storage.session menjawab. Mencatatnya saat
    // itu juga membuat salah satunya hilang: pemulihan menimpa entri tab yang
    // baru dibuat, dan navigasi yang seharusnya mengosongkan daftar tidak
    // menemukan apa pun untuk dikosongkan.
    function whenReady(action) {
        if (ready) {
            action();
        } else {
            rehydrate().then(action);
        }
    }

    // ═══════════════════════════════════════════
    //  LAPORAN UNTUK PANEL
    // ═══════════════════════════════════════════

    function snapshotFor(tabId) {
        const entry = typeof tabId === "number" ? tabs.get(tabId) : null;
        if (!entry) {
            return { tabId: tabId, segments: 0, streams: [] };
        }
        const streams = Array.from(entry.streams.values()).sort((a, b) => b.lastSeen - a.lastSeen);
        return { tabId: tabId, segments: entry.segments, streams: streams };
    }

    function actionApi() {
        return chrome.action || chrome.browser_action;
    }

    function updateBadge(tabId) {
        const api = actionApi();
        if (!api || typeof api.setBadgeText !== "function") {
            return;
        }
        // Badge dipasang PER TAB, bukan global: stream yang terdeteksi di tab
        // lain tidak relevan dengan halaman yang sedang dilihat user.
        if (typeof tabId !== "number" || tabId < 0) {
            return;
        }
        const entry = tabs.get(tabId);
        const count = entry ? entry.streams.size : 0;
        try {
            api.setBadgeText({ tabId: tabId, text: count > 0 ? String(count) : "" });
            api.setBadgeBackgroundColor({ color: "#0b7285" });
        } catch (error) {
            // Badge hiasan semata; kegagalannya tidak boleh mengganggu deteksi.
        }
    }

    function activeTabId(callback) {
        try {
            chrome.tabs.query({ active: true, currentWindow: true }, (found) => {
                if (chrome.runtime.lastError || !found || !found.length) {
                    callback(null);
                    return;
                }
                callback(found[0].id);
            });
        } catch (error) {
            callback(null);
        }
    }

    // ═══════════════════════════════════════════
    //  PEMASANGAN LISTENER
    // ═══════════════════════════════════════════

    function applySettings(value) {
        const source = value && typeof value === "object" ? value : {};
        const sites = Array.isArray(source.disabledSites) ? source.disabledSites : [];
        settings = {
            enabled: source.enabled !== false,
            disabledSites: sites
                .filter((site) => typeof site === "string")
                .map((site) => site.trim().toLowerCase().replace(/^\.+/, "").replace(/\/.*$/, ""))
                .filter((site) => site !== "")
                .slice(0, 200)
        };
    }

    function loadSettings() {
        if (!chrome.storage || !chrome.storage.sync || !chrome.storage.sync.get) {
            return;
        }
        try {
            chrome.storage.sync.get(SETTINGS_KEY, (stored) => {
                if (chrome.runtime.lastError || !stored || !stored[SETTINGS_KEY]) {
                    return;
                }
                applySettings(stored[SETTINGS_KEY]);
            });
        } catch (error) {
            console.warn("DLM:", error);
        }
    }

    function onResponse(details) {
        if (!details || typeof details.tabId !== "number" || details.tabId < 0) {
            // tabId -1 = request dari browser atau dari ekstensi ini sendiri
            // (mis. fetch manifest di atas). Mencatatnya akan membuat
            // pemeriksaan kita sendiri muncul sebagai "stream terdeteksi".
            return;
        }
        const initiator = details.initiator || details.originUrl || details.documentUrl || "";
        if (/^(chrome|moz)-extension:\/\//i.test(initiator)) {
            return;
        }
        if (!/^https?:\/\//i.test(details.url || "")) {
            return;
        }

        // Navigasi utama = halaman baru, jadi state tab itu dibuang: stream
        // dari halaman sebelumnya sudah tidak relevan, dan tanpa pembersihan
        // ini daftarnya tumbuh terus selama tab dipakai menjelajah.
        if (details.type === "main_frame") {
            const entry = tabs.get(details.tabId);
            if (entry && (entry.streams.size > 0 || entry.segments > 0)) {
                entry.streams.clear();
                entry.segments = 0;
                entry.updatedAt = Date.now();
                scheduleFlush();
                updateBadge(details.tabId);
            }
            return;
        }

        if (!settings.enabled || siteBlocked(initiator)) {
            return;
        }
        const kind = classify(headerValue(details.responseHeaders, "content-type"), details.url);
        if (!kind) {
            return;
        }
        if (recordStream(details, kind)) {
            updateBadge(details.tabId);
        }
    }

    function onMessage(message, sender, sendResponse) {
        if (!message || typeof message !== "object") {
            return false;
        }
        if (message.type === QUERY_MESSAGE) {
            // Panel bisa dibuka sesudah service worker dimatikan browser, jadi
            // state dibaca ulang dari storage.session lebih dulu.
            rehydrate().then(() => {
                const snapshot = snapshotFor(message.tabId);
                // Balasannya datar dan hanya berisi apa yang panel perlukan.
                // Pengaturan SENGAJA tidak ikut: sumber kebenarannya
                // chrome.storage.sync, dan mengirim salinan kedua hanya
                // mengundang panel menimpa nilai yang tidak ia baca dari sana.
                sendResponse({
                    ok: true,
                    streams: snapshot.streams,
                    segments: snapshot.segments,
                    sessionStorage: hasSessionStorage(),
                    // webRequest benar-benar terpasang. Kalau false, daftar
                    // kosong itu bukan "tidak ada stream" melainkan "tidak
                    // bisa melihat" — dan panel harus bisa membedakan keduanya.
                    detecting: detecting
                });
            });
            return true; // sendResponse dipanggil asinkron
        }
        if (message.type === RELOAD_MESSAGE) {
            applySettings(message.settings);
            // Tanpa ini tab yang baru dikecualikan dihidupkan lagi oleh
            // pemulihan yang belum selesai.
            whenReady(() => reloadTab(message.tabId, sendResponse));
            return true;
        }
        return false;
    }

    function reloadTab(requested, sendResponse) {
        if (typeof requested !== "number") {
            activeTabId((tabId) => {
                updateBadge(tabId);
                scheduleFlush();
                sendResponse({ ok: true });
            });
            return;
        }
        // Deteksi baru saja dimatikan untuk situs ini: state tab itu dibuang
        // sekarang, jangan menunggu navigasi berikutnya. Tanpa ini, badge
        // tetap menampilkan angka untuk situs yang sudah dikecualikan.
        try {
            chrome.tabs.get(requested, (tab) => {
                const url = chrome.runtime.lastError || !tab ? "" : tab.url || "";
                if (!settings.enabled || siteBlocked(url)) {
                    tabs.delete(requested);
                }
                updateBadge(requested);
                scheduleFlush();
                sendResponse({ ok: true });
            });
        } catch (error) {
            sendResponse({ ok: false });
        }
    }

    function install() {
        // webRequest bisa saja tidak ada — permission-nya dihapus dari
        // manifest, atau browser tidak menyediakannya. Kalau itu terjadi,
        // deteksi memang mati, TAPI listener pesan dan penyimpanan preferensi
        // tetap dipasang: panel harus bisa memberi tahu user kenapa daftarnya
        // kosong, bukan diam saja. Kegagalan yang terlihat jauh lebih berguna
        // daripada kegagalan yang sunyi.
        if (chrome.webRequest && chrome.webRequest.onResponseStarted) {
            chrome.webRequest.onResponseStarted.addListener(
                (details) => whenReady(() => onResponse(details)),
                { urls: ["<all_urls>"], types: OBSERVED_TYPES },
                ["responseHeaders"]
            );
            detecting = true;
        } else {
            console.warn("DLM: webRequest tidak tersedia — deteksi stream nonaktif");
        }

        if (chrome.tabs) {
            chrome.tabs.onRemoved.addListener((tabId) => {
                whenReady(() => {
                    if (tabs.delete(tabId)) {
                        scheduleFlush();
                    }
                });
            });
            chrome.tabs.onActivated.addListener((info) => {
                if (info && typeof info.tabId === "number") {
                    whenReady(() => updateBadge(info.tabId));
                }
            });
        }

        if (chrome.storage && chrome.storage.onChanged) {
            chrome.storage.onChanged.addListener((changes, area) => {
                if (area !== "sync" || !changes[SETTINGS_KEY]) {
                    return;
                }
                applySettings(changes[SETTINGS_KEY].newValue || {});
            });
        }

        chrome.runtime.onMessage.addListener(onMessage);

        loadSettings();
        rehydrate().then(() => {
            activeTabId((tabId) => updateBadge(tabId));
        });
    }

    install();

    // Diekspos untuk tests/sniffer_logic_test.js.
    //
    // Bagian atas adalah fungsi murni: bisa diuji tanpa listener, tanpa state,
    // dan tanpa jaringan. `_internals` di bawahnya ada supaya mesin deteksi —
    // penyaringan request, batas state, dan persistensi — ikut punya cakupan
    // otomatis; ia TIDAK dipakai kode produksi, dan panel tetap hanya boleh
    // lewat pesan QUERY_MESSAGE.
    return {
        classify: classify,
        parseAttributes: parseAttributes,
        parsePlaylist: parsePlaylist,
        summarizeMpd: summarizeMpd,
        parseIsoDuration: parseIsoDuration,
        resolveUrl: resolveUrl,
        headerValue: headerValue,
        hostOf: hostOf,
        constants: {
            SESSION_KEY: SESSION_KEY,
            SETTINGS_KEY: SETTINGS_KEY,
            QUERY_MESSAGE: QUERY_MESSAGE,
            RELOAD_MESSAGE: RELOAD_MESSAGE,
            MAX_MANIFEST_BYTES: MAX_MANIFEST_BYTES,
            MAX_STREAMS_PER_TAB: MAX_STREAMS_PER_TAB,
            MAX_VARIANTS: MAX_VARIANTS,
            MAX_TABS: MAX_TABS,
            OBSERVED_TYPES: OBSERVED_TYPES.slice()
        },
        _internals: {
            tabs: tabs,
            applySettings: applySettings,
            snapshotFor: snapshotFor,
            onMessage: onMessage,
            serialize: serialize,
            flush: flush,
            rehydrate: rehydrate,
            get settings() {
                return settings;
            }
        }
    };
})();
