/* The se_call C boundary against libsenko_core: harness <root> <trash>, where root holds
 * main.rs ("fn main() {}\n") and both folders are absolute. */
#include "senko_code.h"
#include <assert.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
static void release(SeResult r) {
    if (r.buffer) {
        assert(se_call(SE_RELEASE,r.buffer,0,NULL,0).status==SE_OK);
        assert(se_call(SE_RELEASE,r.buffer,0,NULL,0).status==SE_HANDLE);
    }
}
static SeResult call(unsigned op,uint64_t project,uint64_t rev,const char *s) {
    return se_call(op,project,rev,(const uint8_t*)s,s?strlen(s):0);
}
/* Whether the result's bytes contain text. */
static int has(SeResult r,const char *text) {
    size_t n=strlen(text);
    for (size_t i=0;i+n<=r.len;i++) if (!memcmp(r.data+i,text,n)) return 1;
    return 0;
}
int main(int argc,char **argv) {
    assert(argc==3);
    char json[8192];
    snprintf(json,sizeof json,"{\"root\":\"%s\",\"trash\":\"%s\"}",argv[1],argv[2]);
    SeResult r=call(SE_OPEN_PROJECT,0,0,json); assert(r.status==SE_OK && r.project); release(r);
    uint64_t project=r.project;

    r=call(SE_OPEN_FILE,project,0,"{\"path\":\"main.rs\"}"); assert(r.status==SE_OK && r.project==project);
    const char *key="\"buffer\":"; size_t at=0;
    while (at+strlen(key)<=r.len && memcmp(r.data+at,key,strlen(key))) at++;
    assert(at+strlen(key)<r.len);
    char digits[24]={0}; size_t d=0;
    for (size_t i=at+strlen(key);i<r.len && d<20 && r.data[i]>='0' && r.data[i]<='9';i++) digits[d++]=(char)r.data[i];
    uint64_t buffer=strtoull(digits,NULL,10); assert(buffer);
    uint64_t rev=r.revision; release(r);

    snprintf(json,sizeof json,"{\"buffer\":%" PRIu64 ",\"first\":0,\"count\":10}",buffer);
    r=call(SE_LINES,project,0,json); assert(r.status==SE_OK && r.revision==rev);
    assert(has(r,"\"text\":\"fn main() {}\"") && has(r,"\"scopes\":[")); release(r);

    snprintf(json,sizeof json,"{\"buffer\":%" PRIu64 ",\"edits\":[{\"start\":{\"line\":0,\"col\":0},"
             "\"end\":{\"line\":0,\"col\":0},\"text\":\"// senko\\n\"}]}",buffer);
    r=call(SE_EDIT,project,rev,json); assert(r.status==SE_OK && r.revision==rev+1); release(r);
    r=call(SE_EDIT,project,rev,json); assert(r.status==SE_STALE && r.revision==rev+1 && r.len); release(r);
    snprintf(json,sizeof json,"{\"buffer\":%" PRIu64 "}",buffer);
    r=call(SE_UNDO,project,rev+1,json); assert(r.status==SE_OK && r.revision==rev+2); release(r);
    r=call(SE_REDO,project,rev+2,json); assert(r.status==SE_OK && r.revision==rev+3); release(r);
    r=call(SE_SAVE,project,0,json); assert(r.status==SE_OK && r.revision==rev+3);
    assert(has(r,"\"savedRevision\":") && has(r,"\"dirty\":false")); release(r);

    char path[4096]; snprintf(path,sizeof path,"%s/main.rs",argv[1]);
    FILE *f=fopen(path,"rb"); assert(f);
    char saved[64]={0}; size_t n=fread(saved,1,sizeof saved-1,f); fclose(f);
    assert(n==22 && !strcmp(saved,"// senko\nfn main() {}\n"));

    r=call(SE_SEARCH,project,0,"{\"query\":{\"pattern\":\"senko\"}}");
    assert(r.status==SE_OK && has(r,"\"path\":\"main.rs\"") && has(r,"\"truncated\":false")); release(r);
    r=call(SE_SEARCH_CANCEL,project,0,NULL); assert(r.status==SE_OK); release(r);

    r=call(SE_CLOSE_FILE,project,0,json); assert(r.status==SE_OK); release(r);
    r=call(SE_INFO,project,0,json); assert(r.status==SE_HANDLE); release(r);
    r=call(SE_CLOSE_PROJECT,project,0,NULL); assert(r.status==SE_OK);
    r=call(SE_CLOSE_PROJECT,project,0,NULL); assert(r.status==SE_HANDLE);
    r=call(SE_OPEN_FILE,project,0,"{\"path\":\"main.rs\"}"); assert(r.status==SE_HANDLE); release(r);

    r=call(SE_OPEN_PROJECT,0,0,"{\"root\":\"relative\",\"trash\":\"/tmp\"}"); assert(r.status==SE_INVALID); release(r);
    r=se_call(SE_OPEN_PROJECT,0,0,NULL,1); assert(r.status==SE_INVALID && !r.buffer);
    r=se_call(SE_OPEN_PROJECT,0,0,(const uint8_t*)"{}",SIZE_MAX); assert(r.status==SE_INVALID);
    r=call(0,0,0,NULL); assert(r.status==SE_INVALID);
    r=call(SE_EXPAND_SELECTION+1,project,0,NULL); assert(r.status==SE_INVALID);
    assert(call(SE_RELEASE,0,0,NULL).status==SE_HANDLE);

    snprintf(json,sizeof json,"{\"stateDir\":\"%s\"}",argv[2]);
    r=call(SE_CONFIGURE,0,0,json); assert(r.status==SE_OK && !r.len); release(r);
    r=call(SE_CONFIGURE,1,0,json); assert(r.status==SE_INVALID && has(r,"\"badRequest\"")); release(r);
    r=call(SE_JOB_WAIT,0,0,"{\"job\":999999999,\"timeoutMs\":0}");
    assert(r.status==SE_HANDLE && has(r,"\"noJob\"")); release(r);
    r=call(SE_JOB_CANCEL,0,0,"{\"job\":999999999}"); assert(r.status==SE_HANDLE); release(r);
    se_set_credential_provider(NULL);
    puts("C ABI PASS: project, file, lines, edit, stale, undo/redo, save on disk, search, close, errors, checked releases, configure, jobs");
}
