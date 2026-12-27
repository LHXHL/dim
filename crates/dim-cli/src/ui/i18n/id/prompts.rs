pub fn lookup(english: &str) -> Option<&'static str> {
    Some(match english {
        "Reasoning effort" => "Upaya penalaran",
        "Loading reasoning efforts…" => "Memuat pilihan upaya penalaran…",
        "Current: {value}" => "Saat ini: {value}",
        "Model default" => "Bawaan model",
        "This model does not advertise reasoning efforts." => {
            "Model ini tidak menawarkan pilihan upaya penalaran."
        }
        "↑↓ move · 1-9 select · Enter apply · Esc cancel" => {
            "↑↓ pindah · 1-9 pilih · Enter terapkan · Esc batal"
        }
        "Model changed; reopen /effort to choose its reasoning effort." => {
            "Model berubah; buka kembali /effort untuk memilih upaya penalarannya."
        }
        "The agent is still running." => "Agen masih berjalan.",
        "AskUser is waiting for an answer." => "AskUser menunggu jawaban.",
        "A permission request is waiting." => "Permintaan izin menunggu.",
        "Background work may still be active." => "Tugas latar mungkin masih aktif.",
        "Exit dimcode?" => "Keluar dimcode?",
        "Exit" => "Keluar",
        "Stay" => "Tetap",
        "y exit · n stay · ←→ move · enter confirm" => {
            "y keluar · n tetap · ←→ pindah · enter konfirmasi"
        }
        "Update available" => "Pembaruan tersedia",
        "Version {latest} is available (you have {current})." => {
            "Versi {latest} tersedia (terpasang {current})."
        }
        "Update now" => "Perbarui sekarang",
        "To update, exit DimCode and run: {command}" => {
            "Untuk memperbarui, keluar dari DimCode lalu jalankan: {command}"
        }
        "Finish or stop the current work first (a running turn, shell command, or pending prompt)." => {
            "Selesaikan atau hentikan dulu pekerjaan yang berjalan (giliran, perintah shell, atau pertanyaan tertunda)."
        }
        "Waiting for this Session's state after the switch." => {
            "Menunggu status sesi ini setelah peralihan."
        }
        "Waiting for the Session switch to finish." => "Menunggu peralihan sesi selesai.",
        "Checking for updates…" => "Memeriksa pembaruan…",
        "DimCode {version} is up to date." => "DimCode {version} sudah terbaru.",
        "Skip this version" => "Lewati versi ini",
        "Skipped {version}." => "{version} dilewati.",
        "Close" => "Tutup",
        "←→ move · Enter confirm · Esc close" => "←→ pindah · Enter konfirmasi · Esc tutup",
        "Permission required" => "Perlu izin",
        "Allow once" => "Izinkan sekali",
        "Allow always" => "Selalu izinkan",
        "Allow for this session" => "Izinkan untuk sesi ini",
        "Allow for workspace" => "Izinkan untuk ruang kerja",
        "y session · n reject · ←→/Tab move · Enter confirm" => {
            "y sesi · n tolak · ←→/Tab geser · Enter konfirmasi"
        }
        "Reject" => "Tolak",
        "Approve for me" => "Setujui untuk saya",
        "Full access" => "Akses penuh",
        "Run {tool}" => "Jalankan {tool}",
        "edit {count} replacement in {path}" => "edit {count} penggantian di {path}",
        "edit {count} replacements in {path}" => "edit {count} penggantian di {path}",
        "Changing the approvals mode from here is not yet available" => {
            "Ubah mode persetujuan di sini belum tersedia"
        }
        "y allow · n reject · ←→/Tab move · Enter confirm" => {
            "y izinkan · n tolak · ←→/Tab pindah · Enter konfirmasi"
        }
        "Enter submit · Tab edit · / commands · Esc decline" => {
            "Enter kirim · Tab edit · / perintah · Esc tolak"
        }
        "Space toggle · Tab next · / commands · Esc decline" => {
            "Space centang · Tab lanjut · / perintah · Esc tolak"
        }
        "1-9 select · Tab next · / commands · Esc decline" => {
            "1-9 pilih · Tab lanjut · / perintah · Esc tolak"
        }
        "Question" => "Pertanyaan",
        "↑↓ scroll" => "↑↓ gulir",
        "replacements {from}-{to} of {count}" => "penggantian {from}-{to} dari {count}",
        "Question on branch {branch}" => "Pertanyaan dari cabang {branch}",
        "Permission on branch {branch}" => "Izin pada cabang {branch}",
        "Sending answer…" => "Mengirim jawaban…",
        "Question not ready; press Enter to send again" => {
            "Pertanyaan belum siap; Enter untuk kirim lagi"
        }
        "Confirm" => "Konfirmasi",
        "Enter save · Esc back" => "Enter simpan · Esc kembali",
        "Enter submit · 1-9 edit · Tab/←→ back · / commands · Esc decline" => {
            "Enter kirim · 1-9 edit · Tab/←→ kembali · / perintah · Esc tolak"
        }
        "↑↓ move · Space toggle · Enter next · Tab/←→ switch · / commands · Esc decline" => {
            "↑↓ pindah · Space centang · Enter lanjut · Tab/←→ ganti · / perintah · Esc tolak"
        }
        "↑↓ move · 1-9 select · Enter next · Tab/←→ switch · / commands · Esc decline" => {
            "↑↓ pindah · 1-9 pilih · Enter lanjut · Tab/←→ ganti · / perintah · Esc tolak"
        }
        "AskUserQuestion received an invalid payload." => "AskUserQuestion: payload tak valid.",
        "Missing answer for Q{index}" => "P{index} belum dijawab",
        "Type your own answer" => "Ketik jawaban sendiri",
        "Review your answers and press Enter to submit." => {
            "Tinjau jawaban lalu Enter untuk kirim."
        }
        "Not answered" => "Belum dijawab",
        "Tool Approvals" => "Persetujuan Tool",
        "Approval" => "Persetujuan",
        "Ask" => "Tanya",
        "Ask before commands, network, outside writes and unclassified tools" => {
            "Tanya sebelum perintah, jaringan, tulis di luar ruang kerja, dan alat yang tidak terklasifikasi"
        }
        "full access" => "akses penuh",
        "All tools run automatically, bypass permissions" => {
            "Semua tool jalan otomatis, lewati izin"
        }
        "approve for me" => "setujui untuk saya",
        "Agent automatically reviews commands and tool actions. Unsafe commands ask for confirmation; routine actions pass automatically, safe, smart, and convenient." => {
            "Agen otomatis meninjau perintah dan aksi tool. Perintah tak aman minta konfirmasi; aksi rutin lolos otomatis: aman, cerdas, praktis."
        }
        "Default permissions" => "Izin bawaan",
        "default" => "bawaan",
        "Read tools run automatically, write tools require confirmation" => {
            "Tool baca otomatis, tool tulis perlu konfirmasi"
        }
        "current" => "saat ini",
        "↑↓/Tab move · Enter apply · Esc back" => {
            "↑↓/Tab pindah · Enter terapkan · Esc kembali"
        }
        "Confirm Full Access" => "Konfirmasi Akses Penuh",
        "Cancel" => "Batal",
        "Tab switch  Enter confirm  Esc cancel" => "Tab ganti  Enter konfirmasi  Esc batal",
        "Full access reduces confirmation prompts and can run sensitive actions, file changes, or external commands directly. Use it only when you trust the current task." => {
            "Akses penuh mengurangi konfirmasi dan bisa langsung menjalankan aksi sensitif, ubah file, atau perintah eksternal. Pakai hanya jika Anda percaya tugas ini."
        }
        "ran" => "menjalankan",
        "running" => "sedang menjalankan",
        "read" => "membaca",
        "reading" => "sedang membaca",
        "explored" => "menjelajahi",
        "exploring" => "sedang menjelajahi",
        "edited" => "mengedit",
        "editing" => "sedang mengedit",
        "changed" => "mengubah",
        "changing" => "sedang mengubah",
        "Ran code" => "menjalankan kode",
        "Code" => "Kode",
        "Running code" => "sedang menjalankan kode",
        "checked on" => "memeriksa",
        "checking on" => "sedang memeriksa",
        "Explored" => "Menjelajahi",
        "Exploring" => "Sedang menjelajahi",
        "Edited" => "Mengedit",
        "Editing" => "Sedang mengedit",
        "Changed" => "Mengubah",
        "Changing" => "Sedang mengubah",
        "1 file" => "1 file",
        "{count} files" => "{count} file",
        "… {count} more" => "… {count} lagi",
        "1 web page" => "1 halaman web",
        "{count} web pages" => "{count} halaman web",
        "1 skill" => "1 skill",
        "{count} skills" => "{count} skill",
        "1 search" => "1 pencarian",
        "{count} searches" => "{count} pencarian",
        "1 command" => "1 perintah",
        "{count} commands" => "{count} perintah",
        "1 task" => "1 tugas",
        "{count} tasks" => "{count} tugas",
        "1 tool" => "1 tool",
        "{count} tools" => "{count} tool",
        "1 delegation rejected" => "1 delegasi ditolak",
        "{count} delegations rejected" => "{count} delegasi ditolak",
        "{files} and {pages}" => "{files} dan {pages}",
        ", " => ", ",
        " · {count} failed" => " · {count} gagal",
        " · {count} rejected" => " · {count} ditolak",
        "Read" => "Baca",
        "List" => "Daftar",
        "Grep" => "Grep",
        "Search the web" => "Cari di web",
        "Read skill" => "Baca skill",
        "Search git history" => "Cari riwayat git",
        "Edit" => "Edit",
        "Write" => "Tulis",
        "Create" => "Buat",
        " (detached)" => " (latar)",
        "Checked on background task" => "Memeriksa tugas latar",
        "Waiting…" => "Menunggu…",
        "… +{count} lines" => "… +{count} baris",
        "New members from main inherit this policy; existing members retain theirs." => {
            "Anggota baru dari main mewarisi kebijakan ini; anggota yang sudah ada tetap memakai miliknya."
        }
        "Subagent tool approval" => "Persetujuan tool subagen",
        "Resolves to: {path}" => "Mengarah ke: {path}",
        _ => return None,
    })
}
