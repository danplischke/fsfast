# distutils: language = c++
# cython: language_level = 3
"""Prototype: a file for pyarrow whose positional reads take no lock."""
from libc.stdint cimport int64_t
from libcpp.memory cimport shared_ptr
from pyarrow.includes.libarrow cimport CRandomAccessFile
from pyarrow.lib cimport NativeFile

cdef extern from *:
    """
    #include <Python.h>
    #include <atomic>
    #include <cstring>
    #include <arrow/buffer.h>
    #include <arrow/io/interfaces.h>
    #include <arrow/python/common.h>
    #include <arrow/python/pyarrow.h>

    class UnlockedFile : public arrow::io::RandomAccessFile {
     public:
      UnlockedFile(PyObject* read_at, int64_t size) : read_at_(read_at), size_(size) {
        Py_INCREF(read_at_);
      }
      ~UnlockedFile() override {
        if (!Py_IsInitialized()) return;
        PyGILState_STATE s = PyGILState_Ensure();
        Py_DECREF(read_at_);
        PyGILState_Release(s);
      }
      arrow::Status Close() override { closed_ = true; return arrow::Status::OK(); }
      bool closed() const override { return closed_; }
      arrow::Result<int64_t> Tell() const override { return pos_; }
      arrow::Status Seek(int64_t p) override { pos_ = p; return arrow::Status::OK(); }
      arrow::Result<int64_t> GetSize() override { return size_; }

      arrow::Result<std::shared_ptr<arrow::Buffer>> ReadAt(int64_t p, int64_t n) override {
        n = std::max<int64_t>(0, std::min(n, size_ - p));
        return arrow::py::SafeCallIntoPython(
            [&]() -> arrow::Result<std::shared_ptr<arrow::Buffer>> {
              arrow::py::OwnedRef got(PyObject_CallFunction(
                  read_at_, "LL", (long long)p, (long long)n));
              RETURN_NOT_OK(arrow::py::CheckPyError());
              return arrow::py::PyBuffer::FromPyObject(got.obj());
            });
      }
      arrow::Result<int64_t> ReadAt(int64_t p, int64_t n, void* out) override {
        ARROW_ASSIGN_OR_RAISE(auto b, ReadAt(p, n));
        std::memcpy(out, b->data(), b->size());
        return b->size();
      }
      arrow::Result<int64_t> Read(int64_t n, void* out) override {
        ARROW_ASSIGN_OR_RAISE(auto got, ReadAt(pos_, n, out));
        pos_ += got;
        return got;
      }
      arrow::Result<std::shared_ptr<arrow::Buffer>> Read(int64_t n) override {
        ARROW_ASSIGN_OR_RAISE(auto b, ReadAt(pos_, n));
        pos_ += b->size();
        return b;
      }

     private:
      PyObject* read_at_;
      int64_t size_;
      int64_t pos_ = 0;
      std::atomic<bool> closed_{false};
    };
    static std::shared_ptr<arrow::io::RandomAccessFile> unlocked_file(PyObject* f, int64_t n) {
      return std::make_shared<UnlockedFile>(f, n);
    }
    """
    shared_ptr[CRandomAccessFile] unlocked_file(object read_at, int64_t size)


def open_file(read_at, size):
    cdef NativeFile f = NativeFile()
    f.set_random_access_file(unlocked_file(read_at, size))
    f.is_readable = True
    return f


def install():
    """Let pyarrow open files of any fsspec filesystem this way."""
    from pyarrow.fs import FSSpecHandler

    def open_input_file(self, path):
        info = self.fs.info(path)
        if info["type"] != "file":
            raise FileNotFoundError(path)
        fs = self.fs
        return open_file(lambda p, n: fs.cat_file(path, start=p, end=p + n), info["size"])

    FSSpecHandler.open_input_file = open_input_file
