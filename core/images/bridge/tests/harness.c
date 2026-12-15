#include "senko_images.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
static void release(SiResult r) {
    if (r.buffer) {
        assert(si_call(SI_RELEASE,r.buffer,0,NULL,0).status==SI_OK);
        assert(si_call(SI_RELEASE,r.buffer,0,NULL,0).status==SI_HANDLE);
    }
}
static SiResult call(unsigned op,uint64_t id,uint64_t rev,const char *s) {
    return si_call(op,id,rev,(const uint8_t*)s,s?strlen(s):0);
}
int main(int argc,char **argv) {
    assert(argc==3);
    FILE *f=fopen(argv[1],"rb"); assert(f);
    unsigned char input[4096]; size_t n=fread(input,1,sizeof input,f); fclose(f);
    SiResult r=si_call(SI_IMPORT,0,0,input,n); assert(r.status==0);
    uint64_t old=r.session; assert(r.revision==1); release(r);
    r=call(SI_APPLY,old,1,"{\"op\":\"invert\"}"); assert(!r.status && r.revision==2); release(r);
    r=call(SI_APPLY,old,1,"{\"op\":\"invert\"}"); assert(r.status==SI_STALE); release(r);
    r=call(SI_APPLY,old,2,"{\"op\":\"unsupported\"}"); assert(r.status==SI_INVALID); release(r);
    r=call(SI_PREVIEW,old,0,NULL); assert(!r.status && r.width==2 && r.height==1 && r.revision==2 && r.len==8);
    const unsigned char want[]={0,255,255,255,255,0,255,255};
    assert(!memcmp(r.data,want,8)); release(r);
    r=call(SI_APPLY,old,2,"{\"op\":\"undo\"}"); assert(!r.status && r.revision==3); release(r);
    r=call(SI_APPLY,old,3,"{\"op\":\"redo\"}"); assert(!r.status && r.revision==4); release(r);
    SiResult saved=call(SI_SAVE,old,0,NULL); assert(!saved.status && saved.len);
    assert(!call(SI_CLOSE,old,0,NULL).status);
    r=call(SI_CLOSE,old,0,NULL); assert(r.status==SI_HANDLE); release(r);
    r=si_call(SI_OPEN,0,0,saved.data,saved.len); assert(!r.status && r.session!=old && r.revision==1);
    uint64_t fresh=r.session; release(r); release(saved);
    r=call(SI_APPLY,old,1,"{\"op\":\"invert\"}"); assert(r.status==SI_HANDLE); release(r);
    r=call(SI_APPLY,fresh,1,"{\"op\":\"flip_horizontal\"}"); assert(!r.status && r.revision==2); release(r);
    r=call(SI_APPLY,fresh,2,"{\"op\":\"flip_horizontal\"}"); assert(!r.status && r.revision==3); release(r);
    r=call(SI_EXPORT,fresh,0,NULL); assert(!r.status);
    f=fopen(argv[2],"wb"); assert(f); assert(fwrite(r.data,1,r.len,f)==r.len); fclose(f); release(r);
    assert(!call(SI_CLOSE,fresh,0,NULL).status);
    r=si_call(SI_IMPORT,0,0,NULL,0); assert(r.status==SI_INVALID); release(r);
    r=si_call(SI_IMPORT,0,0,NULL,1); assert(r.status==SI_INVALID); release(r);
    r=si_call(SI_IMPORT,0,0,input,SIZE_MAX); assert(r.status==SI_INVALID); release(r);
    r=call(SI_PREVIEW,UINT64_MAX,0,NULL); assert(r.status==SI_HANDLE); release(r);
    assert(call(SI_RELEASE,0,0,NULL).status==SI_HANDLE);
    uint64_t ids[4];
    for (int i=0;i<4;i++) { r=si_call(SI_IMPORT,0,0,input,n); assert(!r.status); ids[i]=r.session; release(r); }
    r=si_call(SI_IMPORT,0,0,input,n); assert(r.status==SI_LIMIT); release(r);
    SiResult buffers[64];
    for (int i=0;i<64;i++) { buffers[i]=call(SI_PREVIEW,ids[0],0,NULL); assert(!buffers[i].status); }
    r=call(SI_PREVIEW,ids[0],0,NULL); assert(r.status==SI_LIMIT); release(r);
    for (int i=0;i<64;i++) release(buffers[i]);
    for (int i=0;i<4;i++) assert(!call(SI_CLOSE,ids[i],0,NULL).status);
    puts("C ABI PASS: pixels, revisions, undo/redo, native reopen, stale identity, errors, checked releases, resource caps");
}
