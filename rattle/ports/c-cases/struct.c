#include <stdint.h>
struct pair { int32_t a, b; };
int32_t sum(struct pair p) { return p.a + p.b; }
