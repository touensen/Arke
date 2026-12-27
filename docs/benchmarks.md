# How the numbers were measured

The table is in the [README](../README.md#performance). Arke 0.14.0-rc.1 (0.14.0-rc.2 for permanent
delete, move, ZIP and the network share), each program with its default settings, measured in
December 2026 on one PC: Intel i9-13900, 64 GB RAM, Samsung 990 PRO
NVMe, Windows 11 (build 26300), with company-managed real-time antivirus, which slows every program
down. File system caches were warm.

Both programs were open side by side, and each test ran in one, then the other, timed by a script
that pressed the keys and read the result from the disk or from the program's own list, the same way
for each. Copy, Recycle Bin and search were also recorded on screen.

- **Copy**: a folder of 20,011 files (154 MB: the source of 440 open-source Rust packages, no
  programs), copied with Ctrl+C and pasted into an empty folder beside it, timed from Ctrl+V until all
  20,011 files were on the disk. Arke uses its fast copy (on by default between local SSDs and to
  Windows shares), which copies several files at once. A copy into the same folder, which needs a new
  name ("- Copy"), goes through Windows' engine in Arke as well and takes about as long as in File
  Explorer.
- **Recycle Bin**: that folder sent to the Recycle Bin with Delete, timed until it was gone from the
  disk. Arke's fast Recycle Bin (on by default for local drives) moves a folder in one step, whatever
  it holds; both restore from the Windows Recycle Bin as usual. Many files selected one by one are
  moved one at a time ([with Microsoft Defender alone](#with-microsoft-defender-alone): 20,000
  files in 26.7 s, File Explorer 43.6 s).
- **Permanent delete**: a folder of the same 20,011 files deleted with Shift+Delete and Enter in the
  confirmation, timed from Enter until it was gone from the disk. Arke empties it on several threads.
- **Move**: 20,000 empty files in one folder, selected with Ctrl+A, cut with Ctrl+X and pasted with
  Ctrl+V into an empty folder on the same drive, timed from Ctrl+V until all were there. File Explorer
  hadn't started 3 s after Ctrl+V, so the script pressed it again; its time counts from the first.
- **ZIP**: a ZIP of 10,019 files (17 MB, the source of open-source Rust packages) opened as a folder,
  everything in it selected, copied and pasted into an empty folder, timed from Ctrl+V until all
  10,019 files were on the disk. Opening the ZIP isn't counted.
- **Network share**: 2,050 small files (a part of the same source code), then a 1 GB text log,
  pasted into a folder on a Windows share of a laptop connected over Wi-Fi (about 20 MB/s), timed
  until every file was there and the log was whole and closed. Arke copies several files at once and
  asks for SMB compression, which shrinks text a lot; files that are already compressed (pictures,
  video, archives) gain from the first only.
- **Search**: each program showing `C:\`, then searching it for `mintty` (`mintty.exe` is in Git's
  folder under Program Files, outside the folders Windows Search indexes), timed from the query until
  the file was in the program's results, for up to 90 s. Arke's search box filters the folder first;
  its "Search subfolders", clicked after typing and counted in its time, covers `C:\` as File Explorer
  does. Inside the indexed folders, File Explorer finds files much faster.
- **Folder**: a folder of 1,000,000 empty files, opened from a cold start of each program in turn
  (File Explorer in a window of its own), timed until the list's part of the window had not changed
  for 3 s; the median of three runs after a warm-up, memory is the working set. The antivirus held
  Arke back for 2 to 4 s at each start before its window appeared (File Pilot's and File Explorer's
  appeared after about 0.4 s); from the window appearing to the full list, Arke took 0.3 s, File
  Pilot 2.7 s and File Explorer 5.3 s. File Pilot (free beta) is only in this test: it has no
  whole-disk search yet.
- **Index**: drive D:, ReFS (the file system of Dev Drives), indexed from scratch: by Arke in a fresh
  profile with the other drives left out, and by Everything 1.4.1 (x64, run as administrator) with a
  new database. ReFS has no master file table to read, unlike NTFS; both found the same 1.32 million
  files and folders. Times are each program's own: Arke's log and Everything's
  debug log.

## With Microsoft Defender alone

The company-managed antivirus of the PC above checks every file a program creates, renames or
deletes, and slows File Explorer down more than Arke. With only Microsoft Defender, as on most home
PCs, both programs are faster and the gaps smaller. Measured the same way, Arke 0.14.0-rc.2 (its ARM64 build)
against File Explorer, in December 2026 on an ARM PC: NVIDIA N1X (20 cores), Kingston NVMe SSD,
Windows 11 (build 28000), Microsoft Defender's real-time protection on and no other antivirus. The
data is different from the table above, so compare the two programs within each table only:
20,034 files (198 MB, the source of 381 open-source Rust packages), and a ZIP of 10,293 such files
(145 MB unpacked).

| | Arke 0.14 | File Explorer |
| --- | --- | --- |
| Copy 20,034 files (198 MB) into another folder | 7.1 s | 41.6 s |
| Send that folder to the Recycle Bin | 0.1 s | 1.5 s |
| Delete a copy of it permanently (Shift+Delete) | 1.1 s | 9.1 s |
| Move 20,000 files into another folder on the same drive | 7.0 s | 19.9 s |
| Send those 20,000 files to the Recycle Bin (Ctrl+A, Delete) | 26.7 s | 43.6 s |
| Extract 10,293 files from a ZIP | 20.8 s | 27.7 s |
Your numbers will differ. Arke logs its own timings in `%LOCALAPPDATA%\Arke\arke.log`, and
`arke --bench index` measures the index on your machine.
