#include "senko_runtime.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static void put64(uint8_t *out, uint64_t value) { for (int i=0;i<8;i++) out[i]=(uint8_t)(value>>(i*8)); }
static void ok(SrResult r) {
    if (r.status == SR_ERROR && r.len) fwrite(r.data,1,r.len,stderr);
    assert(r.status == SR_READY);
    sr_release(r.buffer);
}
static char *native_path(uint64_t session, uint64_t job, const char *path, int write) {
    char payload[4096];int len=snprintf(payload,sizeof payload,"{\"job\":%llu,\"path\":\"%s\",\"write\":%s}",(unsigned long long)job,path,write?"true":"false");
    SrResult r=sr_call(SR_NATIVE_PATH,session,(const uint8_t *)payload,(size_t)len);
    if(r.status==SR_ERROR && r.len)fwrite(r.data,1,r.len,stderr);
    assert(r.status==SR_READY);
    char *value=calloc(r.stdout_len+1,1);assert(value);memcpy(value,r.data,r.stdout_len);sr_release(r.buffer);return value;
}
typedef struct { uint64_t id; int kind, done, sent; size_t used, offset, generated; uint8_t data[65527]; } Job;
static Job jobs[32];
static char output[1048576], errors[1048576];
int main(int argc, char **argv) {
    assert(argc == 6);
    SrResult r=sr_call(SR_CREATE,0,(const uint8_t *)argv[1],strlen(argv[1]));
    uint64_t session=r.session; ok(r);
    size_t outlen=0, errlen=0; int count=0, exited=0, backpressure=0;
    for (int tick=0;tick<200000;tick++) {
        r=sr_call(SR_STEP,session,NULL,0);
        if (r.status == SR_ERROR && r.len) fwrite(r.data,1,r.len,stderr);
        assert(r.status <= SR_EXITED);
        assert(outlen+r.stdout_len<sizeof output && errlen+r.stderr_len<sizeof errors);
        if(r.stdout_len) memcpy(output+outlen,r.data,r.stdout_len);
        if(r.stderr_len) memcpy(errors+errlen,r.data+r.stdout_len,r.stderr_len);
        outlen+=r.stdout_len; errlen+=r.stderr_len;
        uint32_t state=r.status, code=r.code; sr_release(r.buffer);
        if(state==SR_EXITED) { assert(code==(uint32_t)atoi(argv[4])); exited=1; break; }
        for (;;) {
            r=sr_call(SR_NATIVE_NEXT,session,NULL,0);
            if(r.status==SR_WAITING) {sr_release(r.buffer);break;}
            assert(r.status==SR_READY && count<32);
            char *json=calloc(r.stdout_len+1,1); assert(json); memcpy(json,r.data,r.stdout_len);
            Job *job=&jobs[count++]; job->id=r.value;
            job->kind=strstr(json,"\"handler\":\"copy\"")?1:strstr(json,"\"handler\":\"spam\"")?2:strstr(json,"\"handler\":\"exit\"")?3:strstr(json,"\"handler\":\"files\"")?5:strstr(json,"\"handler\":\"stage\"")?6:4;
            free(json); sr_release(r.buffer);
            if(strcmp(argv[5],"cancel")==0) {
                sr_cancel(session);
                uint8_t payload[10]; put64(payload,job->id); payload[8]=1; payload[9]='X';
                r=sr_call(SR_NATIVE_WRITE,session,payload,sizeof payload); assert(r.status==SR_CANCELLED);sr_release(r.buffer);
                r=sr_call(SR_NATIVE_STATUS,session,payload,8); assert(r.status==SR_CANCELLED);sr_release(r.buffer);
                ok(sr_call(SR_CLOSE,session,NULL,0)); puts("PASS native cancellation rejects late output"); return 0;
            }
        }
        for(int i=0;i<count;i++) {
            Job *job=&jobs[i];
            if(job->done) continue;
            uint8_t payload[65536];put64(payload,job->id);
            r=sr_call(SR_NATIVE_STATUS,session,payload,8);
            if(r.status==SR_CANCELLED) {job->done=1;sr_release(r.buffer);continue;}
            assert(r.status==SR_READY);int stopped=r.value==2;sr_release(r.buffer);if(stopped)continue;
            for(int step=0;step<8;step++) {
                if(job->offset<job->used) {
                    payload[8]=job->kind==3?2:1;
                    size_t remaining=job->used-job->offset;
                    memcpy(payload+9,job->data+job->offset,remaining);
                    r=sr_call(SR_NATIVE_WRITE,session,payload,9+remaining);
                    if(r.status==SR_CANCELLED){job->done=1;sr_release(r.buffer);break;}
                    if(r.status==SR_WAITING){backpressure++;sr_release(r.buffer);break;}
                    assert(r.status==SR_READY && r.value<=remaining && r.value>0);
                    if(r.value<remaining)backpressure++;
                    job->offset+=(size_t)r.value;sr_release(r.buffer);
                    continue;
                }
                job->offset=job->used=0;
                if(job->kind==1) {
                    payload[8]=0xf7;payload[9]=0xff;payload[10]=payload[11]=0; // 65527
                    r=sr_call(SR_NATIVE_READ,session,payload,12);
                    if(r.status==SR_WAITING){sr_release(r.buffer);break;}
                    if(r.status==SR_CANCELLED){job->done=1;sr_release(r.buffer);break;}
                    assert(r.status==SR_READY && r.stdout_len<=sizeof job->data);
                    job->used=r.stdout_len;if(job->used)memcpy(job->data,r.data,job->used);sr_release(r.buffer);
                    if(job->used)continue;
                } else if(job->kind==2 && job->generated<200000) {
                    job->used=200000-job->generated;if(job->used>sizeof job->data)job->used=sizeof job->data;
                    memset(job->data,'x',job->used);job->generated+=job->used;continue;
                } else if(job->kind==3 && !job->sent) {
                    const char *message="native-error\n";job->used=strlen(message);memcpy(job->data,message,job->used);job->sent=1;continue;
                } else if(job->kind==4) {break;}
                else if(job->kind==5 && !job->sent) {
                    char *root=native_path(session,job->id,"/mnt",1);
                    char path[4096], target[4096];
                    snprintf(path,sizeof path,"%s/replacement",root);
                    FILE *file=fopen(path,"wb");assert(file);assert(fwrite("new\n",1,4,file)==4);assert(fclose(file)==0);
                    snprintf(target,sizeof target,"%s/value",root);assert(rename(path,target)==0);
                    snprintf(path,sizeof path,"%s/created",root);
                    file=fopen(path,"wb");assert(file);assert(fwrite("created\n",1,8,file)==8);assert(fclose(file)==0);
                    snprintf(path,sizeof path,"%s/obsolete",root);assert(unlink(path)==0);
                    free(root);job->sent=1;
                } else if(job->kind==6 && !job->sent) {
                    char *input=native_path(session,job->id,"/etc/alpine-release",0);
                    FILE *file=fopen(input,"rb");assert(file);char version[64]={0};assert(fread(version,1,sizeof(version)-1,file)>0);assert(strstr(version,"3.21.0"));fclose(file);free(input);
                    char *path=native_path(session,job->id,"/tmp/native-output",1);
                    file=fopen(path,"wb");assert(file);assert(fwrite("staged\n",1,7,file)==7);assert(fclose(file)==0);free(path);
                    path=native_path(session,job->id,"/tmp/from-guest",1);
                    file=fopen(path,"wb");assert(file);assert(fwrite("updated\n",1,8,file)==8);assert(fclose(file)==0);free(path);
                    job->sent=1;
                }
                payload[8]=job->kind==3?23:0;
                ok(sr_call(SR_NATIVE_COMPLETE,session,payload,9));job->done=1;
                r=sr_call(SR_NATIVE_STATUS,session,payload,8);assert(r.status==SR_CANCELLED);sr_release(r.buffer);
                break;
            }
        }
    }
    assert(exited && count>0);
    assert(strcmp(output,argv[2])==0 && strcmp(errors,argv[3])==0);
    if(strcmp(argv[5],"backpressure")==0)assert(backpressure>0);
    ok(sr_call(SR_CLOSE,session,NULL,0));
    puts("PASS native commands, guest descriptors, and exit status");return 0;
}
