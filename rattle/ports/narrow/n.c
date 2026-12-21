#include <stdbool.h>
#include <stdint.h>
int64_t narrow(int8_t a, uint8_t b, int16_t c, uint16_t d, bool e) {
  return (int64_t)a * 1000000 + (int64_t)b * 10000 + (int64_t)c * 100 + (int64_t)d + e;
}
