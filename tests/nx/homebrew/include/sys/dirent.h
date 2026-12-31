#pragma once
#include <sys/types.h>
#define NAME_MAX 255
#define DT_UNKNOWN 0
#define DT_DIR 4
#define DT_REG 8
#define DT_LNK 10
struct dirent { ino_t d_ino; unsigned char d_type; char d_name[NAME_MAX+1]; };
typedef struct DIR DIR;
