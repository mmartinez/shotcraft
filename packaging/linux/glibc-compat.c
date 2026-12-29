/* C code compiled with the headers of glibc 2.38 or newer calls these two instead of strtol and sscanf (AWS-LC does),
   and the binary would not start on older systems. package.sh links these stand-ins, which call the old functions.
   They only lack C23's 0b prefix for binary numbers. No glibc headers here: they would rename these calls too. */
#include <stdarg.h>

long strtol(const char *restrict text, char **restrict end, int base);
int vsscanf(const char *restrict text, const char *restrict format, va_list args);

long __isoc23_strtol(const char *restrict text, char **restrict end, int base) { return strtol(text, end, base); }

int __isoc23_sscanf(const char *restrict text, const char *restrict format, ...) {
  va_list args;
  va_start(args, format);
  int matched = vsscanf(text, format, args);
  va_end(args);
  return matched;
}
