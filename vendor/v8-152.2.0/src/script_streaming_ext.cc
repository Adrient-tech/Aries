// Copyright 2026 the Aries authors. MIT license.
//
// Off-thread script work: streaming parse/compile (ScriptStreamingTask) and
// off-thread code cache deserialization (ConsumeCodeCacheTask).

#include <cstdint>
#include <cstring>
#include <memory>

#include "support.h"
#include "v8-script.h"

using namespace support;

extern "C" {
// Copies up to `capacity` bytes of the next chunk into `buffer` and returns
// the count. 0 ends the stream. Called on the thread that runs the task.
typedef size_t (*aries_stream_read_fn)(void* data, uint8_t* buffer,
                                       size_t capacity);
// Releases `data`. Called once, when V8 destroys the stream.
typedef void (*aries_stream_drop_fn)(void* data);
}

namespace {

constexpr size_t kChunkBytes = 64 * 1024;

class EmbedderSourceStream final
    : public v8::ScriptCompiler::ExternalSourceStream {
 public:
  EmbedderSourceStream(void* data, aries_stream_read_fn read,
                       aries_stream_drop_fn drop)
      : data_(data), read_(read), drop_(drop) {}

  ~EmbedderSourceStream() override {
    if (drop_ != nullptr) drop_(data_);
  }

  EmbedderSourceStream(const EmbedderSourceStream&) = delete;
  EmbedderSourceStream& operator=(const EmbedderSourceStream&) = delete;

  size_t GetMoreData(const uint8_t** src) override {
    // V8 takes ownership of the chunk and frees it with delete[].
    uint8_t* buffer = new uint8_t[kChunkBytes];
    size_t length = read_(data_, buffer, kChunkBytes);
    if (length == 0 || length > kChunkBytes) {
      delete[] buffer;
      *src = nullptr;
      return 0;
    }
    *src = buffer;
    return length;
  }

 private:
  void* data_;
  aries_stream_read_fn read_;
  aries_stream_drop_fn drop_;
};

v8::ScriptCompiler::CachedData* CopyCachedData(const uint8_t* data,
                                               int length) {
  uint8_t* copy = new uint8_t[length > 0 ? length : 1];
  if (length > 0) std::memcpy(copy, data, static_cast<size_t>(length));
  return new v8::ScriptCompiler::CachedData(
      copy, length, v8::ScriptCompiler::CachedData::BufferOwned);
}

}  // namespace

// The V8 archive is built with Chromium's libc++ (`std::__Cr`), and its
// trivial-ABI `unique_ptr` is passed in a register like a plain pointer. This
// translation unit uses the host standard library, so a call that passes a
// `std::unique_ptr` would look for a symbol that does not exist and would pass
// the argument by reference. Bind the two affected entry points by their
// archive symbol names and pass the raw pointer, which the callee owns.
#if defined(ARIES_V8_CUSTOM_LIBCXX) && !defined(_MSC_VER) && \
    !defined(_LIBCPP_ABI_ENABLE_UNIQUE_PTR_TRIVIAL_ABI)
#define ARIES_STREAMING_POINTER_ARGS 1
#if defined(__APPLE__)
#define ARIES_STREAMING_SYMBOL_PREFIX "_"
#else
#define ARIES_STREAMING_SYMBOL_PREFIX ""
#endif
extern "C" {
void aries_v8_streamed_source_construct(
    v8::ScriptCompiler::StreamedSource* self,
    v8::ScriptCompiler::ExternalSourceStream* stream, int encoding)
    __asm__(ARIES_STREAMING_SYMBOL_PREFIX
            "_ZN2v814ScriptCompiler14StreamedSourceC1ENSt4__Cr10unique_ptrINS0_"
            "20ExternalSourceStreamENS2_14default_deleteIS4_EEEENS1_8EncodingE");
v8::ScriptCompiler::ConsumeCodeCacheTask* aries_v8_start_consuming_code_cache(
    v8::Isolate* isolate, v8::ScriptCompiler::CachedData* cached)
    __asm__(ARIES_STREAMING_SYMBOL_PREFIX
            "_ZN2v814ScriptCompiler23StartConsumingCodeCacheEPNS_7IsolateENSt4__"
            "Cr10unique_ptrINS0_10CachedDataENS3_14default_deleteIS5_EEEE");
}
#else
#define ARIES_STREAMING_POINTER_ARGS 0
#endif

extern "C" {

v8::ScriptCompiler::StreamedSource* v8__aries__StreamedSource__NEW(
    void* data, aries_stream_read_fn read, aries_stream_drop_fn drop,
    int encoding) {
#if ARIES_STREAMING_POINTER_ARGS
  void* memory = ::operator new(sizeof(v8::ScriptCompiler::StreamedSource));
  auto* source = static_cast<v8::ScriptCompiler::StreamedSource*>(memory);
  aries_v8_streamed_source_construct(
      source, new EmbedderSourceStream(data, read, drop), encoding);
  return source;
#else
  return new v8::ScriptCompiler::StreamedSource(
      std::make_unique<EmbedderSourceStream>(data, read, drop),
      static_cast<v8::ScriptCompiler::StreamedSource::Encoding>(encoding));
#endif
}

void v8__aries__StreamedSource__DELETE(
    v8::ScriptCompiler::StreamedSource* self) {
  delete self;
}

v8::ScriptCompiler::ScriptStreamingTask* v8__aries__StartStreaming(
    v8::Isolate* isolate, v8::ScriptCompiler::StreamedSource* source,
    bool module) {
  return v8::ScriptCompiler::StartStreaming(
      isolate, source,
      module ? v8::ScriptType::kModule : v8::ScriptType::kClassic);
}

void v8__aries__ScriptStreamingTask__Run(
    v8::ScriptCompiler::ScriptStreamingTask* self) {
  self->Run();
}

void v8__aries__ScriptStreamingTask__DELETE(
    v8::ScriptCompiler::ScriptStreamingTask* self) {
  delete self;
}

const v8::Script* v8__aries__CompileStreamed(
    const v8::Context& context, v8::ScriptCompiler::StreamedSource* source,
    const v8::String& full_source, const v8::ScriptOrigin& origin) {
  return maybe_local_to_ptr(v8::ScriptCompiler::Compile(
      ptr_to_local(&context), source, ptr_to_local(&full_source), origin));
}

const v8::Module* v8__aries__CompileModuleStreamed(
    const v8::Context& context, v8::ScriptCompiler::StreamedSource* source,
    const v8::String& full_source, const v8::ScriptOrigin& origin) {
  return maybe_local_to_ptr(v8::ScriptCompiler::CompileModule(
      ptr_to_local(&context), source, ptr_to_local(&full_source), origin));
}

v8::ScriptCompiler::ConsumeCodeCacheTask* v8__aries__StartConsumingCodeCache(
    v8::Isolate* isolate, const uint8_t* data, int length) {
#if ARIES_STREAMING_POINTER_ARGS
  return aries_v8_start_consuming_code_cache(isolate,
                                             CopyCachedData(data, length));
#else
  return v8::ScriptCompiler::StartConsumingCodeCache(
      isolate, std::unique_ptr<v8::ScriptCompiler::CachedData>(
                   CopyCachedData(data, length)));
#endif
}

void v8__aries__ConsumeCodeCacheTask__Run(
    v8::ScriptCompiler::ConsumeCodeCacheTask* self) {
  self->Run();
}

void v8__aries__ConsumeCodeCacheTask__SourceTextAvailable(
    v8::ScriptCompiler::ConsumeCodeCacheTask* self, v8::Isolate* isolate,
    const v8::String& source, const v8::ScriptOrigin& origin) {
  self->SourceTextAvailable(isolate, ptr_to_local(&source), origin);
}

bool v8__aries__ConsumeCodeCacheTask__ShouldMergeWithExistingScript(
    const v8::ScriptCompiler::ConsumeCodeCacheTask* self) {
  return self->ShouldMergeWithExistingScript();
}

void v8__aries__ConsumeCodeCacheTask__MergeWithExistingScript(
    v8::ScriptCompiler::ConsumeCodeCacheTask* self) {
  self->MergeWithExistingScript();
}

void v8__aries__ConsumeCodeCacheTask__DELETE(
    v8::ScriptCompiler::ConsumeCodeCacheTask* self) {
  delete self;
}

// The compile step reads the rejection flag from the source's CachedData, so
// a consume task always travels with a copy of the same bytes.
void v8__aries__Source__CONSTRUCT_WITH_CONSUME_TASK(
    uninit_t<v8::ScriptCompiler::Source>* buf, const v8::String& source_string,
    const v8::ScriptOrigin& origin, const uint8_t* data, int length,
    v8::ScriptCompiler::ConsumeCodeCacheTask* task) {
  construct_in_place<v8::ScriptCompiler::Source>(
      buf, ptr_to_local(&source_string), origin, CopyCachedData(data, length),
      task);
}

}  // extern "C"
