// Windows gives a program without a console nowhere to write its errors. The window's go to window.log in Sanguine's
// folder, beside the engine's engine.log, unless whoever started it reads them, as the tests do.
#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <io.h>
#include <stdio.h>
#include <wchar.h>

#define LOG_MOST (64 * 1024)

__attribute__((constructor)) static void keep_errors(void) {
    HANDLE given = GetStdHandle(STD_ERROR_HANDLE);
    if (given && given != INVALID_HANDLE_VALUE && GetFileType(given) != FILE_TYPE_UNKNOWN) return;
    wchar_t path[MAX_PATH];
    DWORD n = GetEnvironmentVariableW(L"LOCALAPPDATA", path, MAX_PATH);
    if (n == 0 || n > MAX_PATH - 32) return;
    wcscat_s(path, MAX_PATH, L"\\Sanguine");
    (void)CreateDirectoryW(path, NULL);
    wcscat_s(path, MAX_PATH, L"\\window.log");
    WIN32_FILE_ATTRIBUTE_DATA was;
    bool full = GetFileAttributesExW(path, GetFileExInfoStandard, &was) && (was.nFileSizeHigh > 0 || was.nFileSizeLow > LOG_MOST);
    FILE *out = NULL;
    if (_wfreopen_s(&out, path, full ? L"w" : L"a", stderr) != 0 || !out) return;
    (void)setvbuf(stderr, NULL, _IONBF, 0);
    if (_fileno(stderr) != 2) (void)_dup2(_fileno(stderr), 2);
    (void)SetStdHandle(STD_ERROR_HANDLE, (HANDLE)_get_osfhandle(2));
}
#endif
