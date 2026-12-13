/* ------------------------------------------------------------------------ */
/* LHa for UNIX                                                             */
/*              shuf.c -- extract static Huffman coding                     */
/*                                                                          */
/*      Modified                Nobutaka Watazaki                           */
/*                                                                          */
/*  Ver. 1.14   Source All chagned              1995.01.14  N.Watazaki      */
/* ------------------------------------------------------------------------ */
#include "lha.h"

/* ------------------------------------------------------------------------ */
#undef NP
#undef NP2

#define NP          (8 * 1024 / 64)
#define NP2         (NP * 2 - 1)
/* ------------------------------------------------------------------------ */
static unsigned int np;
/*
 * lh3 復号の現在ブロックの残り符号数。上流では decode_c_st0 の関数内 static だったため、
 * 取消・不正入力で復号を途中終了すると残数が次の lh3 復号へ持ち越され、次の項目が
 * ブロック先頭を読まずに前回の表で復号されていた。ファイルスコープへ移し、
 * decode_start_st0 で毎回 0（= 次の呼出しでブロック先頭を読む）に戻す。
 * 正常に最後まで復号した場合の値の推移は上流と同じ。
 */
static unsigned short st0_blocksize = 0;
/* この復号で文字表を一度でも作ったか。全ゼロ長の文字木が直前の表を引き継げるかの判定に使う。 */
static int st0_c_table_ready = 0;
int             fixed[2][16] = {
    {3, 0x01, 0x04, 0x0c, 0x18, 0x30, 0},   /* old compatible */
    {2, 0x01, 0x01, 0x03, 0x06, 0x0D, 0x1F, 0x4E, 0}    /* 8K buf */
};
/* ------------------------------------------------------------------------ */
/* lh3 */
void
decode_start_st0( /*void*/ )
{
    n_max = 286;
    maxmatch = MAXMATCH;
    init_getbits();
    init_code_cache();
    np = 1 << (LZHUFF3_DICBIT - 6);
    /* 中断した前回の復号のブロック残数を持ち越さない。 */
    st0_blocksize = 0;
    st0_c_table_ready = 0;
}

/* ------------------------------------------------------------------------ */
void
encode_p_st0(unsigned short j)
{
    unsigned short  i;

    i = j >> 6;
    putcode(pt_len[i], pt_code[i]);
    putbits(6, j & 0x3f);
}

/* ------------------------------------------------------------------------ */
static void
ready_made(int method)
{
    int             i, j;
    unsigned int    code, weight;
    int            *tbl;

    tbl = fixed[method];
    j = *tbl++;
    weight = 1 << (16 - j);
    code = 0;
    for (i = 0; i < np; i++) {
        while (*tbl == i) {
            j++;
            tbl++;
            weight >>= 1;
        }
        pt_len[i] = j;
        pt_code[i] = code;
        code += weight;
    }
}

/* ------------------------------------------------------------------------ */
/* lh1 */
void
encode_start_fix( /*void*/ )
{
    n_max = 314;
    maxmatch = 60;
    np = 1 << (12 - 6);
    init_putbits();
    init_code_cache();
    start_c_dyn();
    ready_made(0);
}

/* ------------------------------------------------------------------------ */
static void
read_tree_c( /*void*/ )
{               /* read tree from file */
    int             i, c;

    i = 0;
    while (i < N1) {
        if (getbits(1))
            c_len[i] = getbits(LENFIELD) + 1;
        else
            c_len[i] = 0;
        if (++i == 3 && c_len[0] == 1 && c_len[1] == 1 && c_len[2] == 1) {
            c = getbits(CBIT);
            if (c >= N1) {
                /* 9 bit の値は 286 以上になり得る。古い木を延々とたどらないよう拒否する。 */
                error("Invalid Huffman code");
                exit(1);
            }
            for (i = 0; i < N1; i++)
                c_len[i] = 0;
            for (i = 0; i < 4096; i++)
                c_table[i] = c;
            st0_c_table_ready = 1;
            return;
        }
    }
    /*
     * 原版は単一記号のブロックの文字木を、記号番号を書かずに全ゼロの長さで書く。
     * 上流の make_table は全ゼロ長を何もしない処理として受け入れるので、直前のブロックの表
     * （通常の動的表を含む）をそのまま使う。単一文字表だけに絞ると原版の書庫を復元できない。
     * 直前の表が無い（このブロックが先頭）場合は復号できないので不正入力として扱う。
     */
    for (i = 0; i < N1; i++) {
        if (c_len[i] != 0)
            break;
    }
    if (i == N1) {
        if (!st0_c_table_ready) {
            error("Invalid Huffman code");
            exit(1);
        }
        return;
    }
    make_table(N1, c_len, 12, c_table);
    st0_c_table_ready = 1;
}

/* ------------------------------------------------------------------------ */
/*
 * 位置群が 1 つだけの省略表現（長さ 1,1,1 の後に群番号）を読んだときは 1 を返す。
 * この場合 pt_table は埋め済みで符号長はすべて 0 なので、make_table を呼んではならない
 * （全 0 の長さを不完全な表として拒否し、原版が読める書庫を復号できなくなる）。
 */
static int
read_tree_p(/*void*/)
{               /* read tree from file */
    int             i, c;

    i = 0;
    while (i < NP) {
        pt_len[i] = getbits(LENFIELD);
        if (++i == 3 && pt_len[0] == 1 && pt_len[1] == 1 && pt_len[2] == 1) {
            c = getbits(LZHUFF3_DICBIT - 6);
            for (i = 0; i < NP; i++)
                pt_len[i] = 0;
            for (i = 0; i < 256; i++)
                pt_table[i] = c;
            return 1;
        }
    }
    /*
     * 原版は位置群が 1 つ（群 0）だけのブロックでも 128 個の長さをすべて 0 で書く。
     * 上流の make_table は直前の表を引き継ぐが、原版がこの形で表すのは群 0 だけなので、
     * 意図的に群 0 の表へ固定して make_table を省く。
     */
    for (i = 0; i < NP; i++) {
        if (pt_len[i] != 0)
            return 0;
    }
    for (i = 0; i < 256; i++)
        pt_table[i] = 0;
    return 1;
}

/* ------------------------------------------------------------------------ */
/* lh1 */
void
decode_start_fix(/*void*/)
{
    n_max = 314;
    maxmatch = 60;
    init_getbits();
    init_code_cache();
    np = 1 << (LZHUFF1_DICBIT - 6);
    start_c_dyn();
    ready_made(0);
    make_table(np, pt_len, 8, pt_table);
}

/* ------------------------------------------------------------------------ */
/* lh3 */
unsigned short
decode_c_st0(/*void*/)
{
    int             i, j;

    if (st0_blocksize == 0) {   /* read block head */
        int             single_group = 0;

        st0_blocksize = getbits(BUFBITS);   /* read block blocksize */
        read_tree_c();
        if (getbits(1)) {
            single_group = read_tree_p();
        }
        else {
            ready_made(1);
        }
        if (!single_group)
            make_table(NP, pt_len, 8, pt_table);
    }
    st0_blocksize--;
    j = c_table[peekbits(12)];
    if (j < N1)
        fillbuf(c_len[j]);
    else {
        fillbuf(12);
        i = bitbuf;
        do {
            if ((short) i < 0)
                j = right[j];
            else
                j = left[j];
            i <<= 1;
        } while (j >= N1);
        fillbuf(c_len[j] - 12);
    }
    if (j == N1 - 1)
        j += getbits(EXTRABITS);
    return j;
}

/* ------------------------------------------------------------------------ */
/* lh1, 3 */
unsigned short
decode_p_st0(/*void*/)
{
    int             i, j;

    j = pt_table[peekbits(8)];
    if (j < np) {
        fillbuf(pt_len[j]);
    }
    else {
        fillbuf(8);
        i = bitbuf;
        do {
            if ((short) i < 0)
                j = right[j];
            else
                j = left[j];
            i <<= 1;
        } while (j >= np);
        fillbuf(pt_len[j] - 8);
    }
    return (j << 6) + getbits(6);
}
